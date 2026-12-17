//! Authorized, read-only relay for original store analytics reports.
use super::*;
use axum::body::Body;
use axum::extract::rejection::QueryRejection;
use store_provider::reports::{
    self as report, Action, Command, FileInfo, Granularity, Kind, Origin, PlaySource, Scope,
};

pub(super) const APP_DOWNLOADS_DETAILED: &str = "App Downloads Detailed";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReportQuery {
    #[serde(rename = "filter[name]")]
    name: Option<String>,
    #[serde(rename = "filter[processingDate]")]
    processing_date: Option<String>,
    #[serde(rename = "filter[granularity]")]
    granularity: Option<AppleGranularity>,
    #[serde(rename = "reportType")]
    report_type: Option<String>,
    month: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum AppleGranularity {
    Daily,
    Weekly,
    Monthly,
}

impl ReportQuery {
    fn parse(self, platform: Platform) -> Result<report::Query> {
        let invalid = || {
            StoreError::new(
                422,
                "invalid_store_report_query",
                match platform {
                    Platform::Ios => {
                        "Use filter[name], filter[processingDate], and optional filter[granularity]"
                    }
                    Platform::Android => "Use reportType and month",
                },
            )
        };
        let mut query = match platform {
            Platform::Ios if self.report_type.is_none() && self.month.is_none() => report::Query {
                kind: match self.name.as_deref() {
                    Some(APP_DOWNLOADS_DETAILED) => Some(Kind::AppleDownloadsDetailed),
                    name => Kind::APPLE
                        .into_iter()
                        .find(|kind| kind.apple_name() == name),
                }
                .ok_or_else(invalid)?,
                period: self.processing_date.ok_or_else(invalid)?,
                granularity: self.granularity.map(|value| match value {
                    AppleGranularity::Daily => Granularity::Daily,
                    AppleGranularity::Weekly => Granularity::Weekly,
                    AppleGranularity::Monthly => Granularity::Monthly,
                }),
            },
            Platform::Android
                if self.name.is_none()
                    && self.processing_date.is_none()
                    && self.granularity.is_none() =>
            {
                report::Query {
                    kind: Kind::GOOGLE
                        .into_iter()
                        .find(|kind| kind.google_name() == self.report_type.as_deref())
                        .ok_or_else(invalid)?,
                    period: self.month.ok_or_else(invalid)?,
                    granularity: None,
                }
            }
            _ => return Err(invalid().into()),
        };
        query.validate(platform)?;
        Ok(query)
    }
}

fn invalid_reply() -> StoreError {
    StoreError::new(502, "invalid_connector_reply", "Invalid store report reply")
}

fn route(
    state: &ApiState,
    platform: Platform,
    identifier: &str,
) -> std::result::Result<(String, Scope), StoreError> {
    state.registry.require_forwarding(platform)?;
    let (node_id, scope) = state.registry.report_route(platform, identifier)?;
    let node = state.registry.get(&node_id)?;
    if node.kind != ConnectorKind::Store || !node.enabled {
        return Err(StoreError::new(
            503,
            "connector_disabled",
            "Store Connector is disabled",
        ));
    }
    Ok((node_id, scope))
}

async fn command(
    state: &ApiState,
    node_id: &str,
    scope: &Scope,
    action: Action,
) -> std::result::Result<Value, StoreError> {
    let reply = state
        .transport
        .store_report(
            node_id,
            Command {
                scope: scope.clone(),
                action,
            },
        )
        .await?;
    if reply.status == 200 {
        return Ok(reply.body);
    }
    let error = &reply.body["error"];
    let code = error["code"]
        .as_str()
        .filter(|code| {
            code.len() <= 80 && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        })
        .ok_or_else(invalid_reply)?;
    let message = error["message"]
        .as_str()
        .filter(|message| message.len() <= 250)
        .ok_or_else(invalid_reply)?;
    if !(400..=599).contains(&reply.status) {
        return Err(invalid_reply());
    }
    Err(StoreError::new(reply.status, code, message))
}

fn valid_file(info: &FileInfo, platform: Platform) -> bool {
    let extension = if platform == Platform::Ios {
        ".txt.gz"
    } else {
        ".csv"
    };
    (1..=report::MAX_FILE).contains(&info.size_bytes)
        && Uuid::parse_str(&info.file_id).is_ok()
        && info.file_name.ends_with(extension)
        && info.file_name.len() <= 128
        && info
            .file_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && match (&info.origin, platform) {
            (Origin::Apple { segment, checksum }, Platform::Ios) => {
                !segment.is_empty()
                    && checksum.len() == 32
                    && checksum.bytes().all(|b| b.is_ascii_hexdigit())
            }
            (Origin::Google { name, generation }, Platform::Android) => {
                name.starts_with("stats/")
                    && name.ends_with(".csv")
                    && !generation.is_empty()
                    && generation.bytes().all(|b| b.is_ascii_digit())
            }
            _ => false,
        }
}

pub(super) async fn list(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<logs::RequestContext>,
    Path((platform, identifier)): Path<(Platform, String)>,
    query: std::result::Result<Query<ReportQuery>, QueryRejection>,
) -> Result<Json<Value>> {
    let Query(query) = query.map_err(|_| {
        StoreError::new(
            422,
            "invalid_store_report_query",
            "Invalid report query parameters",
        )
    })?;
    let query = query.parse(platform)?;
    let (node_id, scope) = route(&state, platform, &identifier)?;
    let result = command(&state, &node_id, &scope, Action::List { query }).await;
    state.registry.logs.record(logs::Event {
        name: "store.reports.list",
        request_id: Some(context.0),
        connector_id: Some(node_id),
        platform: Some(platform),
        identifier: Some(identifier.clone()),
        status: Some(result.as_ref().err().map_or(200, |e| e.status)),
        details: json!({"errorCode":result.as_ref().err().map(|e| e.code.as_str())}),
    });
    let body = result?;
    let files: Vec<FileInfo> =
        serde_json::from_value(body["files"].clone()).map_err(|_| invalid_reply())?;
    if files.len() > 200 || files.iter().any(|file| !valid_file(file, platform)) {
        return Err(invalid_reply().into());
    }
    let collection = files.iter().map(|file| {
        let url = format!("{}/v1/store-management/apps/{platform}/{identifier}/reports/{}", state.public_url, file.file_id);
        match &file.origin {
            Origin::Apple { segment, checksum } => json!({
                "type":"analyticsReportSegments", "id":segment,
                "attributes":{"checksum":checksum,"sizeInBytes":file.size_bytes,"url":url},
            }),
            Origin::Google { name, generation } => json!({
                "kind":"storage#object","name":name,"generation":generation,"size":file.size_bytes.to_string(),"mediaLink":url,
            }),
        }
    }).collect::<Vec<_>>();
    Ok(Json(match platform {
        Platform::Ios => json!({"data":collection}),
        Platform::Android => json!({"kind":"storage#objects","items":collection}),
    }))
}

struct Download {
    state: Arc<ApiState>,
    context: logs::RequestContext,
    node_id: String,
    scope: Scope,
    info: FileInfo,
    offset: u64,
    finished: bool,
}

impl Download {
    fn record(&self, event: &'static str, status: u16) {
        self.state.registry.logs.record(logs::Event {
            name: event,
            request_id: Some(self.context.0.clone()),
            connector_id: Some(self.node_id.clone()),
            platform: Some(self.scope.platform),
            identifier: Some(self.scope.identifier.clone()),
            status: Some(status),
            details: json!({"sizeBytes":self.info.size_bytes,"transferredBytes":self.offset}),
        });
    }

    async fn chunk(&self) -> std::result::Result<Vec<u8>, StoreError> {
        let (node, scope) = route(&self.state, self.scope.platform, &self.scope.identifier)?;
        if node != self.node_id || scope != self.scope {
            return Err(StoreError::new(
                409,
                "store_report_account_changed",
                "Report account or source changed; list reports again",
            ));
        }
        let length = (self.info.size_bytes - self.offset).min(u64::from(report::CHUNK)) as u32;
        let body = command(
            &self.state,
            &node,
            &scope,
            Action::Read {
                file_id: self.info.file_id.clone(),
                offset: self.offset,
                length,
            },
        )
        .await?;
        if body["fileId"].as_str() != Some(&self.info.file_id)
            || body["offset"].as_u64() != Some(self.offset)
            || body["sizeBytes"].as_u64() != Some(self.info.size_bytes)
        {
            return Err(invalid_reply());
        }
        let encoded = body["data"]
            .as_str()
            .filter(|s| s.len() == (length as usize).div_ceil(3) * 4)
            .ok_or_else(invalid_reply)?;
        let bytes = store_protocol::upload::decode_chunk(encoded).map_err(|_| invalid_reply())?;
        if bytes.len() != length as usize {
            return Err(invalid_reply());
        }
        Ok(bytes)
    }

    async fn next(mut self) -> std::result::Result<Option<(Vec<u8>, Self)>, std::io::Error> {
        if self.finished {
            return Ok(None);
        }
        match self.chunk().await {
            Ok(bytes) => {
                self.offset += bytes.len() as u64;
                if self.offset == self.info.size_bytes {
                    self.finished = true;
                    self.record("store.reports.download_completed", 200);
                }
                Ok(Some((bytes, self)))
            }
            Err(error) => {
                self.finished = true;
                self.record("store.reports.download_failed", error.status);
                Err(std::io::Error::other("Store report transfer interrupted"))
            }
        }
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        if !self.finished {
            self.record("store.reports.download_cancelled", 499);
        }
    }
}

pub(super) async fn download(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<logs::RequestContext>,
    Path((platform, identifier, id)): Path<(Platform, String, Uuid)>,
) -> Result<Response> {
    let (node_id, scope) = route(&state, platform, &identifier)?;
    let id = id.to_string();
    let body = command(
        &state,
        &node_id,
        &scope,
        Action::Open {
            file_id: id.clone(),
        },
    )
    .await?;
    let info: FileInfo =
        serde_json::from_value(body["file"].clone()).map_err(|_| invalid_reply())?;
    if info.file_id != id || !valid_file(&info, platform) {
        return Err(invalid_reply().into());
    }
    let headers = [
        (
            header::CONTENT_TYPE,
            if platform == Platform::Ios {
                "application/gzip".to_owned()
            } else {
                "text/csv".to_owned()
            },
        ),
        (header::CONTENT_LENGTH, info.size_bytes.to_string()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", info.file_name),
        ),
    ];
    let download = Download {
        state,
        context,
        node_id,
        scope,
        info,
        offset: 0,
        finished: false,
    };
    download.record("store.reports.download_started", 200);
    let stream = futures_util::stream::try_unfold(download, Download::next);
    Ok((headers, Body::from_stream(stream)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SourceInput {
    #[serde(deserialize_with = "required_source")]
    source: Option<PlaySource>,
}

fn required_source<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<PlaySource>, D::Error> {
    Option::<PlaySource>::deserialize(d)
}

pub(super) async fn get_source(
    State(state): State<Arc<ApiState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    Ok(Json(
        json!({"source":state.registry.play_report_source(&id)?}),
    ))
}

pub(super) async fn set_source(
    State(state): State<Arc<ApiState>>,
    Path(id): Path<String>,
    Json(input): Json<SourceInput>,
) -> Result<Json<Value>> {
    state
        .registry
        .set_play_report_source(&id, input.source.as_ref())?;
    Ok(Json(json!({"source":input.source})))
}
