use super::*;
use tokio::io::AsyncReadExt;

impl Gateway {
    pub(super) async fn google_binary(&self, r: &StoreRequest) -> Result<Value> {
        let input = binary::input(r)?;
        // Finish downloading/validating before opening Google's short-lived edit.
        let (file, length) = self.binary_file(&input).await?;
        let root = format!(
            "/androidpublisher/v3/applications/{}",
            escape(&r.bundle_identifier)
        );
        // Rollout status alone cannot identify an approved-but-unpublished release.
        let summary = self
            .api(
                Platform::Android,
                Method::GET,
                &format!("{root}/tracks/{}/releases", binary::TRACK),
                None,
            )
            .await?;
        if summary.get("releases").is_some_and(|v| !v.is_array()) {
            return Err(StoreError::new(
                502,
                "invalid_store_response",
                "Google returned invalid release lifecycle information",
            ));
        }
        if arr(&summary, "releases").iter().any(|v| {
            !matches!(
                s(v, "releaseLifecycleState"),
                "RELEASE_LIFECYCLE_STATE_DRAFT" | "RELEASE_LIFECYCLE_STATE_PUBLISHED"
            )
        }) {
            return Err(StoreError::new(409,"google_release_requires_console","This track has pending, in-review, rejected or approved unpublished changes; manage them in Google Play Console first"));
        }
        let edit = self
            .api(
                Platform::Android,
                Method::POST,
                &format!("{root}/edits"),
                Some(json!({})),
            )
            .await?;
        let path = format!("{root}/edits/{}", escape(id(&edit)?));
        let result = self.google_binary_edit(&input, file, length, &path).await;
        if result.is_err() {
            // A missing commit response is uncertain: never replay the upload/commit.
            let _ = self.google_discard_edit(&path).await;
        }
        result
    }

    async fn google_binary_edit(
        &self,
        input: &binary::BinaryInput,
        file: std::fs::File,
        length: u64,
        path: &str,
    ) -> Result<Value> {
        let target = format!("{path}/tracks/{}", binary::TRACK);
        let existing = self
            .api(Platform::Android, Method::GET, &target, None)
            .await?;
        let mut releases = match existing.get("releases") {
            None => Vec::new(),
            Some(Value::Array(items)) => items.clone(),
            _ => {
                return Err(StoreError::new(
                    502,
                    "invalid_store_response",
                    "Google returned an invalid track",
                ))
            }
        };
        let drafts: Vec<_> = releases
            .iter()
            .filter(|v| v["status"] == "draft")
            .cloned()
            .collect();
        if drafts.len() > 1 {
            return Err(StoreError::new(
                409,
                "google_draft_ambiguous",
                "Multiple drafts require manual handling in Google Play Console",
            ));
        }
        if !drafts.is_empty() && !input.replace_draft {
            return Err(StoreError::new(
                409,
                "google_draft_exists",
                "The target track already has a draft; manage it in Google Play Console first",
            ));
        }
        let uploaded = tokio::time::timeout(
            Duration::from_secs(1800),
            self.google_package_upload(input, file, length, path),
        )
        .await
        .map_err(|_| {
            mutation_error(
                StoreError::new(
                    504,
                    "binary_upload_timeout",
                    "Google package transfer timed out; do not replay automatically",
                ),
                true,
            )
        })??;
        let version = uploaded
            .get("versionCode")
            .and_then(|v| {
                v.as_u64()
                    .map(|v| v.to_string())
                    .or_else(|| v.as_str().map(str::to_owned))
            })
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(|| {
                mutation_error(
                    StoreError::new(
                        502,
                        "invalid_store_response",
                        "Google upload response has no versionCode",
                    ),
                    true,
                )
            })?;
        let replaced = !drafts.is_empty();
        let mut draft = drafts.into_iter().next().unwrap_or_else(|| json!({}));
        draft["versionCodes"] = json!([version]);
        draft["status"] = json!("draft");
        if let Some(name) = &input.release_name {
            draft["name"] = json!(name);
        }
        releases.retain(|v| v["status"] != "draft");
        releases.push(draft);
        let updated = self
            .api(
                Platform::Android,
                Method::PUT,
                &target,
                Some(json!({"track":binary::TRACK,"releases":releases})),
            )
            .await?;
        if !arr(&updated, "releases").iter().any(|v| {
            v["status"] == "draft"
                && arr(v, "versionCodes")
                    .iter()
                    .any(|n| n.as_str() == Some(&version))
        }) {
            return Err(StoreError::new(
                502,
                "google_draft_unconfirmed",
                "Google did not confirm the new version as draft; edit was not committed",
            ));
        }
        // Never set completed/inProgress, cancel reviews, or fall back to an unsafe commit.
        self.api(
            Platform::Android,
            Method::POST,
            &format!("{path}:commit?changesInReviewBehavior=ERROR_IF_IN_REVIEW"),
            None,
        )
        .await?;
        Ok(succeeded(
            json!({"track":binary::TRACK,"versionCode":version,"releaseStatus":"draft","replacedDraft":replaced,"submittedForReview":false}),
        ))
    }

    async fn google_package_upload(
        &self,
        input: &binary::BinaryInput,
        file: std::fs::File,
        length: u64,
        path: &str,
    ) -> Result<Value> {
        self.limit(Platform::Android).await?;
        let token = self.token(Platform::Android).await?;
        let kind = if input.format == "aab" {
            "bundles"
        } else {
            "apks"
        };
        let base = Url::parse(&self.inner.config.google_upload_base_url)
            .map_err(|_| invalid("Invalid Google upload endpoint"))?;
        let initiate = self
            .inner
            .client
            .post(format!(
                "{}/upload{path}/{kind}?uploadType=resumable",
                base.as_str().trim_end_matches('/')
            ))
            .bearer_auth(&token)
            .header(reqwest::header::CONTENT_LENGTH, 0)
            .header("x-upload-content-type", input.mime())
            .header("x-upload-content-length", length);
        let response = self
            .send_logged(initiate, Some(Platform::Android), "binary_upload_start")
            .await?;
        if !response.status().is_success() {
            return mutation_json(response, true).await;
        }
        let session = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| base.join(v).ok())
            .ok_or_else(|| upstream("Google upload session has no valid Location"))?;
        let same_origin = session.origin() == base.origin();
        let google_origin = base.scheme() == "https"
            && matches!(
                base.host_str(),
                Some("androidpublisher.googleapis.com" | "www.googleapis.com")
            )
            && session.scheme() == "https"
            && matches!(
                session.host_str(),
                Some("androidpublisher.googleapis.com" | "www.googleapis.com")
            );
        if !(same_origin || google_origin)
            || !session.username().is_empty()
            || session.password().is_some()
            || session.fragment().is_some()
            || !session.path().starts_with(&format!("/upload{path}/{kind}"))
        {
            return Err(upstream("Google returned an unsafe package upload session"));
        }
        let mut file = tokio::fs::File::from_std(file);
        let mut offset = 0;
        while offset < length {
            let count = (length - offset).min(8 * 1024 * 1024) as usize;
            let mut bytes = vec![0u8; count];
            file.read_exact(&mut bytes)
                .await
                .map_err(|_| binary::storage())?;
            let next = offset + count as u64;
            self.limit(Platform::Android).await?;
            let request = self
                .inner
                .client
                .put(session.clone())
                .bearer_auth(&token)
                .timeout(Duration::from_secs(300))
                .header(reqwest::header::CONTENT_TYPE, input.mime())
                .header(
                    reqwest::header::CONTENT_RANGE,
                    format!("bytes {offset}-{}/{length}", next - 1),
                )
                .body(bytes);
            let response = self
                .send_logged(request, Some(Platform::Android), "binary_upload_chunk")
                .await?;
            if next == length {
                return mutation_json(response, true).await;
            }
            if response.status().as_u16() != 308
                || response
                    .headers()
                    .get(reqwest::header::RANGE)
                    .and_then(|v| v.to_str().ok())
                    != Some(format!("bytes=0-{}", next - 1).as_str())
            {
                if !response.status().is_success() && response.status().as_u16() != 308 {
                    return mutation_json(response, true).await;
                }
                return Err(mutation_error(
                    upstream("Google did not acknowledge the exact package byte range"),
                    true,
                ));
            }
            offset = next;
        }
        Err(invalid("Package is empty"))
    }
}
