//! Android package contracts, separate from store image assets.
use super::*;
use jsonwebtoken::{decode, DecodingKey, Validation};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom};
use store_protocol::upload::{self, UploadClaims, UploadInput};

pub const MAX_BYTES: u64 = 1024 * 1024 * 1024;
pub const ISSUER: &str = "testflying-store-api-binary";
pub const OPERATION: &str = "upload_android_binary_draft";
pub const TRACK: &str = "internal";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BinaryInput {
    pub format: String,
    pub release_name: Option<String>,
    pub download_url: Option<String>,
    pub asset_id: Option<String>,
    pub sha256: Option<String>,
    #[serde(default)]
    pub replace_draft: bool,
}
impl BinaryInput {
    pub fn validate(&self) -> Result<()> {
        if !matches!(self.format.as_str(), "aab" | "apk")
            || self.release_name.as_ref().is_some_and(|s| {
                s.is_empty() || s.chars().count() > 50 || s.chars().any(char::is_control)
            })
            || self.download_url.is_some() == self.asset_id.is_some()
            || self
                .asset_id
                .as_deref()
                .is_some_and(|v| !upload::valid_asset_id(v))
            || self.sha256.as_deref().is_some_and(|v| !valid_hash(v))
        {
            return Err(invalid(
                "Binary upload requires format aab/apk and exactly one downloadUrl or assetId",
            ));
        }
        if let Some(source) = &self.download_url {
            let url = Url::parse(source).map_err(|_| invalid("Invalid package downloadUrl"))?;
            if source.len() > 8192
                || !matches!(url.scheme(), "http" | "https")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                return Err(invalid(
                    "Package URL requires HTTP(S) without credentials or fragment",
                ));
            }
        }
        Ok(())
    }
    pub fn mime(&self) -> &'static str {
        mime(&self.format)
    }
}
pub fn mime(format: &str) -> &'static str {
    if format == "apk" {
        "application/vnd.android.package-archive"
    } else {
        "application/octet-stream"
    }
}
pub fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|v| v.is_ascii_hexdigit())
}
pub fn validate_file(file: &UploadInput) -> Result<()> {
    let format = if file.file_name.ends_with(".aab") {
        "aab"
    } else if file.file_name.ends_with(".apk") {
        "apk"
    } else {
        ""
    };
    if format.is_empty()
        || file.file_name.len() <= 4
        || file.file_name.len() > 255
        || file
            .file_name
            .chars()
            .any(|c| c.is_control() || c == '/' || c == '\\')
        || file.content_type != mime(format)
        || file.size_bytes == 0
        || file.size_bytes > MAX_BYTES
        || !valid_hash(&file.sha256)
    {
        return Err(invalid("Package file requires .aab/.apk, matching contentType, size 1..1073741824, and SHA-256"));
    }
    Ok(())
}
pub fn verify(ticket: &str, key: &str, connector: &str) -> Result<UploadClaims> {
    let key = hex::decode(key).map_err(|_| upload::invalid_token())?;
    if key.len() != 32 {
        return Err(upload::invalid_token());
    }
    let mut validation = Validation::new(Algorithm::HS256);
    validation.set_issuer(&[ISSUER]);
    validation.set_audience(&[format!("connector:{connector}")]);
    validation.leeway = 0;
    let claims = decode::<UploadClaims>(ticket, &DecodingKey::from_secret(&key), &validation)
        .map_err(|_| upload::invalid_token())?
        .claims;
    let now = upload::now()?;
    if claims.connector_id != connector
        || claims.platform != Platform::Android
        || claims.iat > now + 30
        || claims.exp <= claims.iat
        || claims.exp > claims.iat + upload::TOKEN_SECONDS
        || !upload::valid_asset_id(&claims.asset_id)
        || store_protocol::validate_identifier(&claims.bundle_identifier).is_err()
        || validate_file(&claims.file).is_err()
    {
        return Err(upload::invalid_token());
    }
    Ok(claims)
}
pub fn is_request(r: &StoreRequest) -> bool {
    matches!(
        r.operation,
        Operation::Sync | Operation::StartStoreImageSync
    ) && r.payload["operation"] == OPERATION
}
pub fn input(r: &StoreRequest) -> Result<BinaryInput> {
    if r.platform != Platform::Android {
        return Err(invalid("Binary uploads require Android"));
    }
    let mut value = r.payload.clone();
    value
        .as_object_mut()
        .ok_or_else(|| invalid("Invalid binary payload"))?
        .remove("operation");
    let input: BinaryInput =
        serde_json::from_value(value).map_err(|_| invalid("Invalid binary upload fields"))?;
    input.validate()?;
    Ok(input)
}
pub fn check_space(file: &std::fs::File, bytes: u64) -> Result<()> {
    if fs2::available_space(std::env::temp_dir()).map_err(|_| storage())?
        < 20 * 1024 * 1024 * 1024 + bytes
    {
        return Err(StoreError::new(
            507,
            "binary_storage_full",
            "Package storage must retain 20 GiB free space",
        ));
    }
    file.metadata().map_err(|_| storage())?;
    Ok(())
}
pub fn validate_zip(file: &mut std::fs::File) -> Result<()> {
    file.seek(SeekFrom::Start(0)).map_err(|_| storage())?;
    let mut signature = [0u8; 4];
    file.read_exact(&mut signature)
        .map_err(|_| invalid("Package is not a ZIP archive"))?;
    file.seek(SeekFrom::Start(0)).map_err(|_| storage())?;
    if signature != *b"PK\x03\x04" {
        return Err(invalid(
            "AAB/APK must be a ZIP archive; Google validates package contents and signing",
        ));
    }
    Ok(())
}
pub fn storage() -> StoreError {
    StoreError::new(
        507,
        "binary_storage",
        "Cannot access temporary package storage",
    )
}

impl Gateway {
    pub(super) async fn binary_file(&self, input: &BinaryInput) -> Result<(std::fs::File, u64)> {
        if let Some(id) = &input.asset_id {
            let assets = self
                .inner
                .binary_assets
                .clone()
                .ok_or_else(|| invalid("Package uploads unavailable"))?;
            let (file, info) = assets.open_binary(id)?;
            if !info.file_name.ends_with(&format!(".{}", input.format))
                || info.content_type != input.mime()
                || input
                    .sha256
                    .as_ref()
                    .is_some_and(|v| !v.eq_ignore_ascii_case(&info.sha256))
            {
                return Err(invalid("Package asset format or SHA-256 does not match"));
            }
            return Ok((file, info.size_bytes));
        }
        use tokio::io::{AsyncSeekExt, AsyncWriteExt};
        let response = self
            .inner
            .client
            .get(input.download_url.as_ref().unwrap())
            .timeout(Duration::from_secs(1800))
            .send()
            .await
            .map_err(|_| {
                StoreError::new(502, "binary_download_failed", "Package download failed")
            })?;
        if !response.status().is_success() {
            return Err(StoreError::new(
                502,
                "binary_download_failed",
                "Package source returned an HTTP error",
            ));
        }
        let expected = response.content_length();
        if expected.is_some_and(|v| v > MAX_BYTES) {
            return Err(invalid("Package exceeds 1 GiB"));
        }
        let file = tempfile::tempfile().map_err(|_| storage())?;
        check_space(&file, expected.unwrap_or(MAX_BYTES))?;
        let mut file = tokio::fs::File::from_std(file);
        let mut response = response;
        let mut length = 0u64;
        let mut digest = Sha256::new();
        while let Some(bytes) = response.chunk().await.map_err(|_| {
            StoreError::new(
                502,
                "binary_download_failed",
                "Package body download failed",
            )
        })? {
            length += bytes.len() as u64;
            if length > MAX_BYTES {
                return Err(invalid("Package exceeds 1 GiB"));
            }
            file.write_all(&bytes).await.map_err(|_| storage())?;
            digest.update(&bytes);
        }
        if length == 0
            || expected.is_some_and(|v| v != length)
            || input
                .sha256
                .as_ref()
                .is_some_and(|v| !v.eq_ignore_ascii_case(&hex::encode(digest.finalize())))
        {
            return Err(invalid("Package download size or SHA-256 does not match"));
        }
        file.flush().await.map_err(|_| storage())?;
        file.seek(SeekFrom::Start(0)).await.map_err(|_| storage())?;
        let mut file = file.into_std().await;
        validate_zip(&mut file)?;
        Ok((file, length))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_sources_fields_platform_and_tickets() {
        let base = json!({"format":"aab","downloadUrl":"https://example.test/app.aab"});
        let parsed: BinaryInput = serde_json::from_value(base.clone()).unwrap();
        assert_eq!(TRACK, "internal");
        parsed.validate().unwrap();
        for (key, value) in [
            ("track", json!("production")),
            ("status", json!("completed")),
            ("sendForReview", json!(true)),
            ("versionCode", json!(99)),
        ] {
            let mut value2 = base.clone();
            value2[key] = value;
            assert!(serde_json::from_value::<BinaryInput>(value2).is_err());
        }
        for value in [
            json!({"format":"zip","downloadUrl":"https://example.test/a"}),
            json!({"format":"aab"}),
            json!({"format":"aab","assetId":"00000000-0000-4000-8000-000000000001","downloadUrl":"https://example.test/a"}),
            json!({"format":"aab","downloadUrl":"https://user:secret@example.test/a"}),
            json!({"format":"aab","downloadUrl":"file:///tmp/test"}),
        ] {
            assert!(serde_json::from_value::<BinaryInput>(value)
                .unwrap()
                .validate()
                .is_err());
        }
        let key = "02".repeat(32);
        let now = upload::now().unwrap();
        let claims = UploadClaims {
            iss: ISSUER.into(),
            aud: "connector:test".into(),
            iat: now,
            exp: now + 1800,
            asset_id: "00000000-0000-4000-8000-000000000001".into(),
            connector_id: "test".into(),
            platform: Platform::Android,
            bundle_identifier: "com.example.app".into(),
            file: UploadInput {
                file_name: "app.aab".into(),
                content_type: mime("aab").into(),
                size_bytes: 8,
                sha256: "a".repeat(64),
            },
        };
        let ticket = upload::sign(&claims, &key).unwrap();
        verify(&ticket, &key, "test").unwrap();
        assert!(upload::verify(&ticket, &key, "test").is_err());
        assert!(verify(&ticket, &key, "other").is_err());
        let mut image = claims;
        image.iss = "testflying-store-api".into();
        assert!(verify(&upload::sign(&image, &key).unwrap(), &key, "test").is_err());
    }
}
