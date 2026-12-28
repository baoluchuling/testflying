//! Authorized, read-only relay for original store analytics reports.
mod archive;

use super::*;
use axum::body::Body;
use axum::extract::rejection::QueryRejection;
use store_provider::reports::{
    self as report, Action, Command, FileInfo, Granularity, Kind, Origin, PlaySource, Scope,
};

pub(super) const APP_DOWNLOADS_DETAILED: &str = "App Downloads Detailed";
pub(super) const MAX_ARCHIVE_REPORT_BYTES: u64 = 2 * report::MAX_FILE;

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
    language: Option<String>,
    #[serde(rename = "filter[instanceId]")]
    instance_id: Option<String>,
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
                    Platform::Android => {
                        "Use reportType and month, with optional language for clicks"
                    }
                },
            )
        };
        let mut query = match platform {
            Platform::Ios if self.report_type.is_none() && self.month.is_none() => report::Query {
                kind: self
                    .name
                    .as_deref()
                    .and_then(report::apple_kind)
                    .ok_or_else(invalid)?,
                period: self.processing_date.ok_or_else(invalid)?,
                granularity: self.granularity.map(|value| match value {
                    AppleGranularity::Daily => Granularity::Daily,
                    AppleGranularity::Weekly => Granularity::Weekly,
                    AppleGranularity::Monthly => Granularity::Monthly,
                }),
                instance_id: self.instance_id,
                language: self.language,
            },
            Platform::Android
                if self.name.is_none()
                    && self.processing_date.is_none()
                    && self.granularity.is_none()
                    && self.instance_id.is_none() =>
            {
                report::Query {
                    kind: Kind::GOOGLE
                        .into_iter()
                        .find(|kind| kind.google_name() == self.report_type.as_deref())
                        .ok_or_else(invalid)?,
                    period: self.month.ok_or_else(invalid)?,
                    granularity: None,
                    instance_id: None,
                    language: self.language,
                }
            }
            _ => return Err(invalid().into()),
        };
        query.validate(platform)?;
        Ok(query)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AppleInstanceFilters {
    #[serde(rename = "filter[name]")]
    name: String,
    #[serde(rename = "filter[processingDate]")]
    processing_dates: Option<String>,
    #[serde(rename = "filter[granularity]")]
    granularities: Option<String>,
    limit: Option<u16>,
    cursor: Option<String>,
}

fn invalid_instances() -> StoreError {
    StoreError::new(
        422,
        "invalid_store_report_query",
        "Invalid Apple report instance filters",
    )
}

impl AppleInstanceFilters {
    fn parse(&self) -> Result<report::AppleInstancesQuery> {
        let mut query = report::AppleInstancesQuery {
            kind: report::apple_kind(&self.name).ok_or_else(invalid_instances)?,
            processing_dates: self
                .processing_dates
                .iter()
                .flat_map(|dates| dates.split(','))
                .map(str::to_owned)
                .collect(),
            granularities: self
                .granularities
                .iter()
                .flat_map(|values| values.split(','))
                .map(|value| match value {
                    "DAILY" => Ok(Granularity::Daily),
                    "WEEKLY" => Ok(Granularity::Weekly),
                    "MONTHLY" => Ok(Granularity::Monthly),
                    _ => Err(invalid_instances()),
                })
                .collect::<std::result::Result<_, _>>()?,
            limit: self.limit.unwrap_or(50),
            cursor: self.cursor.clone(),
        };
        query.validate()?;
        Ok(query)
    }

    fn next_url(&self, base: &str, cursor: &str) -> Result<reqwest::Url> {
        let mut url = reqwest::Url::parse(base).map_err(|_| invalid_reply())?;
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("filter[name]", &self.name)
            .append_pair("cursor", cursor);
        if let Some(dates) = &self.processing_dates {
            pairs.append_pair("filter[processingDate]", dates);
        }
        if let Some(granularities) = &self.granularities {
            pairs.append_pair("filter[granularity]", granularities);
        }
        if let Some(limit) = self.limit {
            pairs.append_pair("limit", &limit.to_string());
        }
        drop(pairs);
        Ok(url)
    }
}

fn parse_query(
    query: std::result::Result<Query<ReportQuery>, QueryRejection>,
    platform: Platform,
) -> Result<report::Query> {
    let Query(query) = query.map_err(|_| {
        StoreError::new(
            422,
            "invalid_store_report_query",
            "Invalid report query parameters",
        )
    })?;
    query.parse(platform)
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

#[derive(Clone)]
struct ReportAccess {
    state: Arc<ApiState>,
    context: logs::RequestContext,
    node_id: String,
    scope: Scope,
}

impl ReportAccess {
    fn new(
        state: Arc<ApiState>,
        context: logs::RequestContext,
        platform: Platform,
        identifier: &str,
    ) -> Result<Self> {
        let (node_id, scope) = route(&state, platform, identifier)?;
        Ok(Self {
            state,
            context,
            node_id,
            scope,
        })
    }

    fn ensure_current_route(&self) -> std::result::Result<(), StoreError> {
        let (node, scope) = route(&self.state, self.scope.platform, &self.scope.identifier)?;
        if node != self.node_id || scope != self.scope {
            return Err(StoreError::new(
                409,
                "store_report_account_changed",
                "Report account or source changed; list reports again",
            ));
        }
        Ok(())
    }

    async fn list_files(&self, query: report::Query, refresh: bool) -> Result<Vec<FileInfo>> {
        let (event, action) = if refresh {
            ("store.reports.refresh", Action::Refresh { query })
        } else {
            ("store.reports.list", Action::List { query })
        };
        let result = command(&self.state, &self.node_id, &self.scope, action).await;
        self.state.registry.logs.record(logs::Event {
            name: event,
            request_id: Some(self.context.0.clone()),
            connector_id: Some(self.node_id.clone()),
            platform: Some(self.scope.platform),
            identifier: Some(self.scope.identifier.clone()),
            status: Some(result.as_ref().err().map_or(200, |e| e.status)),
            details: json!({"errorCode":result.as_ref().err().map(|e| e.code.as_str())}),
        });
        let body = result?;
        let files: Vec<FileInfo> =
            serde_json::from_value(body["files"].clone()).map_err(|_| invalid_reply())?;
        if files.len() > 200
            || files
                .iter()
                .any(|file| !valid_file(file, self.scope.platform))
        {
            return Err(invalid_reply().into());
        }
        Ok(files)
    }

    async fn open(&self, id: String) -> Result<Download> {
        self.ensure_current_route()?;
        let body = command(
            &self.state,
            &self.node_id,
            &self.scope,
            Action::Open {
                file_id: id.clone(),
            },
        )
        .await?;
        let info: FileInfo =
            serde_json::from_value(body["file"].clone()).map_err(|_| invalid_reply())?;
        if info.file_id != id || !valid_file(&info, self.scope.platform) {
            return Err(invalid_reply().into());
        }
        let download = Download {
            access: self.clone(),
            info,
            offset: 0,
            finished: false,
        };
        download.record("store.reports.download_started", 200);
        Ok(download)
    }
}

pub(super) async fn google_stats(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<logs::RequestContext>,
    Path(identifier): Path<String>,
) -> Result<Json<report::GoogleStats>> {
    let access = ReportAccess::new(state, context, Platform::Android, &identifier)?;
    let body = command(
        &access.state,
        &access.node_id,
        &access.scope,
        Action::GoogleStats,
    )
    .await?;
    access.ensure_current_route()?;
    let stats: report::GoogleStats = serde_json::from_value(body).map_err(|_| invalid_reply())?;
    if !stats.valid_for(&identifier) {
        return Err(invalid_reply().into());
    }
    Ok(Json(stats))
}

pub(super) async fn list(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<logs::RequestContext>,
    Path((platform, identifier)): Path<(Platform, String)>,
    query: std::result::Result<Query<ReportQuery>, QueryRejection>,
) -> Result<Json<Value>> {
    let query = parse_query(query, platform)?;
    let access = ReportAccess::new(state.clone(), context, platform, &identifier)?;
    let files = access.list_files(query, false).await?;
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

pub(super) async fn list_apple_instances(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<logs::RequestContext>,
    Path((platform, identifier)): Path<(Platform, String)>,
    filters: std::result::Result<Query<AppleInstanceFilters>, QueryRejection>,
) -> Result<Json<Value>> {
    if platform != Platform::Ios {
        return Err(invalid_instances().into());
    }
    let Query(filters) = filters.map_err(|_| invalid_instances())?;
    let query = filters.parse()?;
    let access = ReportAccess::new(state.clone(), context, platform, &identifier)?;
    let page: report::AppleInstancePage = serde_json::from_value(
        command(
            &state,
            &access.node_id,
            &access.scope,
            Action::AppleInstances { query },
        )
        .await?,
    )
    .map_err(|_| invalid_reply())?;
    if page.instances.len() > usize::from(report::MAX_APPLE_INSTANCES) {
        return Err(invalid_reply().into());
    }
    let base = format!(
        "{}/v1/store-management/apps/ios/{identifier}/reports",
        state.public_url
    );
    let mut data = Vec::with_capacity(page.instances.len());
    for instance in page.instances {
        let file_url = |endpoint: &str| -> Result<String> {
            let mut url = reqwest::Url::parse(endpoint).map_err(|_| invalid_reply())?;
            url.query_pairs_mut()
                .append_pair("filter[name]", &filters.name)
                .append_pair("filter[processingDate]", &instance.processing_date)
                .append_pair("filter[granularity]", instance.granularity.apple())
                .append_pair("filter[instanceId]", &instance.id);
            Ok(url.to_string())
        };
        data.push(json!({
            "type":"analyticsReportInstances",
            "id":instance.id,
            "attributes":{"processingDate":instance.processing_date,"granularity":instance.granularity.apple()},
            "relationships":{"segments":{"links":{"related":file_url(&base)?}}},
            "links":{"download":file_url(&format!("{base}/download"))?},
        }));
    }
    let next = page
        .next_cursor
        .map(|cursor| {
            if !report::apple_cursor_is_valid(&cursor) || Some(&cursor) == filters.cursor.as_ref() {
                return Err(invalid_reply().into());
            }
            filters
                .next_url(&format!("{base}/instances"), &cursor)
                .map(|url| url.to_string())
        })
        .transpose()?;
    Ok(Json(json!({"data":data,"links":{"next":next}})))
}

struct Download {
    access: ReportAccess,
    info: FileInfo,
    offset: u64,
    finished: bool,
}

impl Download {
    fn record(&self, event: &'static str, status: u16) {
        let access = &self.access;
        access.state.registry.logs.record(logs::Event {
            name: event,
            request_id: Some(access.context.0.clone()),
            connector_id: Some(access.node_id.clone()),
            platform: Some(access.scope.platform),
            identifier: Some(access.scope.identifier.clone()),
            status: Some(status),
            details: json!({"sizeBytes":self.info.size_bytes,"transferredBytes":self.offset}),
        });
    }

    async fn chunk(&self) -> std::result::Result<Vec<u8>, StoreError> {
        let access = &self.access;
        access.ensure_current_route()?;
        let length = (self.info.size_bytes - self.offset).min(u64::from(report::CHUNK)) as u32;
        let body = command(
            &access.state,
            &access.node_id,
            &access.scope,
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

    async fn read(&mut self) -> std::result::Result<Option<Vec<u8>>, StoreError> {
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
                Ok(Some(bytes))
            }
            Err(error) => {
                self.finished = true;
                self.record("store.reports.download_failed", error.status);
                Err(error)
            }
        }
    }

    fn into_response(self) -> Response {
        let size = self.info.size_bytes;
        let name = self.info.file_name.clone();
        let content_type = match self.access.scope.platform {
            Platform::Ios => "application/gzip",
            Platform::Android => "text/csv",
        };
        let stream = futures_util::stream::try_unfold(self, |mut download| async move {
            let bytes = download
                .read()
                .await
                .map_err(|_| std::io::Error::other("Store report transfer interrupted"))?;
            Ok::<_, std::io::Error>(bytes.map(|bytes| (bytes, download)))
        });
        attachment(content_type, &name, size, Body::from_stream(stream))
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
    let access = ReportAccess::new(state, context, platform, &identifier)?;
    Ok(access.open(id.to_string()).await?.into_response())
}

pub(super) async fn download_query(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<logs::RequestContext>,
    Path((platform, identifier)): Path<(Platform, String)>,
    query: std::result::Result<Query<ReportQuery>, QueryRejection>,
) -> Result<Response> {
    let query = parse_query(query, platform)?;
    download_matching_reports(state, context, platform, &identifier, query, false).await
}

pub(super) async fn refresh_download(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<logs::RequestContext>,
    Path((platform, identifier)): Path<(Platform, String)>,
    query: std::result::Result<Query<ReportQuery>, QueryRejection>,
) -> Result<Response> {
    let query = parse_query(query, platform)?;
    download_matching_reports(state, context, platform, &identifier, query, true).await
}

async fn download_matching_reports(
    state: Arc<ApiState>,
    context: logs::RequestContext,
    platform: Platform,
    identifier: &str,
    query: report::Query,
    refresh: bool,
) -> Result<Response> {
    let name = format!("{}-{}.zip", query.kind.slug(), query.period);
    let always_zip = query.kind == report::Kind::GooglePromotion;
    let access = ReportAccess::new(state, context, platform, identifier)?;
    let files = access.list_files(query, refresh).await?;
    match files.as_slice() {
        [] => Err(StoreError::new(
            404,
            "store_report_empty",
            "No report files are available for the requested period",
        )
        .into()),
        [file] if !always_zip => Ok(access.open(file.file_id.clone()).await?.into_response()),
        _ => archive::download(&access, &name, files).await,
    }
}

fn attachment(content_type: &str, name: &str, size: u64, body: Body) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type.to_owned()),
            (header::CONTENT_LENGTH, size.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        body,
    )
        .into_response()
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
