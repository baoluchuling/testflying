use super::*;
use std::time::Instant;
use store_provider::reports::{self, Action, Command, FileInfo, Query, Request, Scope, Segment};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
    sync::Mutex,
};

const MAX_CATALOGS: usize = 48;
const MAX_STORED: u64 = 256 * 1024 * 1024;
const MAX_CACHED_FILES: usize = 32;

#[derive(Default)]
pub(crate) struct ReportCache {
    work: Mutex<()>,
    catalogs: Mutex<Vec<Catalog>>,
}

struct Catalog {
    scope: Scope,
    query: Query,
    expires: Instant,
    files: Vec<Entry>,
}

struct Entry {
    info: FileInfo,
    segment: Segment,
    downloaded: Option<Downloaded>,
}

struct Downloaded {
    file: File,
    used_at: Instant,
}

fn busy() -> StoreError {
    StoreError::new(
        409,
        "store_report_busy",
        "Store Connector is fetching a report; retry shortly",
    )
}

fn find<'a>(
    catalogs: &'a mut [Catalog],
    scope: &Scope,
    id: &str,
) -> Result<&'a mut Entry, StoreError> {
    catalogs
        .iter_mut()
        .filter(|catalog| &catalog.scope == scope && catalog.expires > Instant::now())
        .flat_map(|catalog| &mut catalog.files)
        .find(|file| file.info.file_id == id)
        .ok_or_else(reports::unavailable)
}

impl ReportCache {
    fn prune(catalogs: &mut Vec<Catalog>) {
        let now = Instant::now();
        catalogs.retain(|catalog| {
            catalog.expires > now
                || catalog.files.iter().any(|file| {
                    file.downloaded
                        .as_ref()
                        .is_some_and(|d| now.duration_since(d.used_at) < Duration::from_secs(120))
                })
        });
        for file in catalogs.iter_mut().flat_map(|catalog| &mut catalog.files) {
            if file
                .downloaded
                .as_ref()
                .is_some_and(|d| now.duration_since(d.used_at) >= Duration::from_secs(900))
            {
                file.downloaded = None;
            }
        }
    }

    pub(crate) fn maintenance(&self) {
        if let (Ok(_work), Ok(mut catalogs)) = (self.work.try_lock(), self.catalogs.try_lock()) {
            Self::prune(&mut catalogs);
        }
    }

    fn reserve(catalogs: &mut [Catalog], expected: u64) -> Result<(), StoreError> {
        loop {
            let files = catalogs.iter_mut().flat_map(|catalog| &mut catalog.files);
            let mut bytes = 0;
            let mut count = 0;
            let mut oldest = None;
            for file in files {
                if let Some(downloaded) = &file.downloaded {
                    count += 1;
                    bytes += file.info.size_bytes;
                    if oldest.is_none()
                        || Some(downloaded.used_at) < oldest.as_ref().map(|(at, _)| *at)
                    {
                        oldest = Some((downloaded.used_at, file));
                    }
                }
            }
            if bytes + expected <= MAX_STORED && count < MAX_CACHED_FILES {
                return Ok(());
            }
            let Some((at, oldest)) = oldest else {
                return Err(reports::local_error());
            };
            if at.elapsed() < Duration::from_secs(120) {
                return Err(busy());
            }
            oldest.downloaded = None;
        }
    }
}

impl Executor {
    pub(crate) async fn execute_report(&self, request: Request) -> StoreReply {
        let scope = &request.store_report.scope;
        let operation = match &request.store_report.action {
            Action::List { .. } => "list",
            Action::Open { .. } => "open",
            Action::Read { .. } => "read",
        };
        let result = tokio::time::timeout(
            Duration::from_secs(110),
            self.report_command(&request.store_report),
        )
        .await
        .unwrap_or_else(|_| {
            Err(StoreError::new(
                504,
                "store_report_timeout",
                "Store report request timed out",
            ))
        });
        if let Some(log) = &self.log {
            if operation != "read" || result.is_err() {
                log.event("store.report", json!({
                    "requestId":request.request_id,"platform":scope.platform,"bundleIdentifier":scope.identifier,
                    "operation":operation,"errorCode":result.as_ref().err().map(|e|e.code.as_str()),
                }));
            }
        }
        StoreReply::from_result(request.request_id, result)
    }

    async fn report_command(&self, command: &Command) -> Result<serde_json::Value, StoreError> {
        let scope = &command.scope;
        store_protocol::validate_identifier(&scope.identifier)?;
        if !self.config.platform_mode.supports(scope.platform)
            || self.config.provider.mode != "live"
        {
            return Err(StoreError::new(
                422,
                "store_report_platform_unavailable",
                "Store Connector does not have this live platform configured",
            ));
        }
        if scope
            .account_fingerprint
            .as_deref()
            .is_some_and(|fingerprint| {
                self.gateway.account_fingerprint(scope.platform).as_deref() != Some(fingerprint)
            })
        {
            return Err(StoreError::new(
                409,
                "store_report_account_changed",
                "Store account credentials changed; refresh the app catalog",
            ));
        }
        match &command.action {
            Action::List { query } => self.list_reports(scope, query.clone()).await,
            Action::Open { file_id } => self.open_report(scope, file_id).await,
            Action::Read {
                file_id,
                offset,
                length,
            } => self.read_report(scope, file_id, *offset, *length).await,
        }
    }

    async fn list_reports(
        &self,
        scope: &Scope,
        mut query: Query,
    ) -> Result<serde_json::Value, StoreError> {
        query.validate(scope.platform)?;
        let work = {
            let mut catalogs = self.report_cache.catalogs.lock().await;
            let work = self.report_cache.work.try_lock();
            if work.is_ok() {
                ReportCache::prune(&mut catalogs);
            }
            if let Some(catalog) = catalogs
                .iter()
                .find(|c| &c.scope == scope && c.query == query && c.expires > Instant::now())
            {
                return Ok(catalog_response(catalog));
            }
            work.map_err(|_| busy())?
        };
        let _work = work;
        let segments = match scope.platform {
            Platform::Ios => {
                let app_id = scope
                    .apple_app_id
                    .as_deref()
                    .ok_or_else(reports::unavailable)?;
                self.gateway
                    .apple_report_files(
                        &self.apple_analytics_token()?,
                        app_id,
                        self.saved_apple_report_request(app_id).as_deref(),
                        &query,
                    )
                    .await?
            }
            Platform::Android => {
                let source = scope.play_source.as_ref().ok_or_else(|| {
                    StoreError::new(
                        409,
                        "google_report_bucket_unconfigured",
                        "Configure the Play Cloud Storage bucket for this Android account",
                    )
                })?;
                self.gateway
                    .google_report_files(source, &scope.identifier, &query)
                    .await?
            }
        };
        let ttl = if segments.is_empty() || scope.platform == Platform::Ios {
            300
        } else {
            3600
        };
        let mut catalogs = self.report_cache.catalogs.lock().await;
        if catalogs.len() >= MAX_CATALOGS {
            let old = catalogs.iter().position(|c| {
                c.files.iter().all(|file| {
                    file.downloaded
                        .as_ref()
                        .is_none_or(|d| d.used_at.elapsed() >= Duration::from_secs(120))
                })
            });
            catalogs.remove(old.ok_or_else(busy)?);
        }
        let expires = Instant::now() + Duration::from_secs(ttl);
        let extension = download_extension(scope.platform);
        let mut granularity = String::new();
        if let Some(value) = query.granularity {
            granularity = format!(
                "-{}",
                match value {
                    reports::Granularity::Daily => "daily",
                    reports::Granularity::Weekly => "weekly",
                    reports::Granularity::Monthly => "monthly",
                }
            );
        }
        let files = segments
            .into_iter()
            .enumerate()
            .map(|(index, segment)| Entry {
                info: FileInfo {
                    file_id: uuid::Uuid::new_v4().to_string(),
                    file_name: format!(
                        "{}-{}{}-{}.{extension}",
                        query.kind.slug(),
                        query.period,
                        granularity,
                        index + 1
                    ),
                    size_bytes: segment.size,
                    origin: segment.origin.clone(),
                },
                segment,
                downloaded: None,
            })
            .collect();
        let catalog = Catalog {
            scope: scope.clone(),
            query,
            expires,
            files,
        };
        let reply = catalog_response(&catalog);
        catalogs.push(catalog);
        Ok(reply)
    }

    async fn open_report(&self, scope: &Scope, id: &str) -> Result<serde_json::Value, StoreError> {
        {
            let mut catalogs = self.report_cache.catalogs.lock().await;
            if let Some(reply) = opened(find(&mut catalogs, scope, id)?) {
                return Ok(reply);
            }
        }
        let _work = self.report_cache.work.try_lock().map_err(|_| busy())?;
        let segment = {
            let mut catalogs = self.report_cache.catalogs.lock().await;
            let file = find(&mut catalogs, scope, id)?;
            if let Some(reply) = opened(file) {
                return Ok(reply);
            }
            let segment = file.segment.clone();
            ReportCache::reserve(&mut catalogs, segment.size)?;
            segment
        };
        let apple_token = (scope.platform == Platform::Ios)
            .then(|| self.apple_analytics_token())
            .transpose()?;
        let mut file = File::from_std(tempfile::tempfile().map_err(|_| reports::local_error())?);
        self.gateway
            .stage_report(scope, &segment, apple_token.as_deref(), &mut file)
            .await?;
        let mut catalogs = self.report_cache.catalogs.lock().await;
        // A valid reference can expire while its upstream download is in progress.
        // The active preparation lock keeps the catalog around until staging completes.
        let entry = catalogs
            .iter_mut()
            .filter(|catalog| &catalog.scope == scope)
            .flat_map(|catalog| &mut catalog.files)
            .find(|entry| entry.info.file_id == id)
            .ok_or_else(reports::unavailable)?;
        entry.downloaded = Some(Downloaded {
            file,
            used_at: Instant::now(),
        });
        opened(entry).ok_or_else(reports::local_error)
    }

    async fn read_report(
        &self,
        scope: &Scope,
        id: &str,
        offset: u64,
        length: u32,
    ) -> Result<serde_json::Value, StoreError> {
        let mut catalogs = self.report_cache.catalogs.lock().await;
        let entry = catalogs
            .iter_mut()
            .filter(|c| &c.scope == scope)
            .flat_map(|c| &mut c.files)
            .find(|f| f.info.file_id == id)
            .ok_or_else(reports::unavailable)?;
        if length == 0
            || length > reports::CHUNK
            || offset
                .checked_add(u64::from(length))
                .is_none_or(|end| end > entry.info.size_bytes)
        {
            return Err(StoreError::new(
                422,
                "invalid_report_range",
                "Invalid report file range",
            ));
        }
        let downloaded = entry.downloaded.as_mut().ok_or_else(reports::unavailable)?;
        if downloaded.used_at.elapsed() >= Duration::from_secs(120) {
            return Err(reports::unavailable());
        }
        let mut bytes = vec![0; length as usize];
        downloaded
            .file
            .seek(std::io::SeekFrom::Start(offset))
            .await
            .map_err(|_| reports::local_error())?;
        downloaded
            .file
            .read_exact(&mut bytes)
            .await
            .map_err(|_| reports::local_error())?;
        downloaded.used_at = Instant::now();
        Ok(
            json!({"fileId":id,"sizeBytes":entry.info.size_bytes,"offset":offset,"data":upload::encode_chunk(&bytes)}),
        )
    }
}

fn catalog_response(catalog: &Catalog) -> serde_json::Value {
    json!({
        "files":catalog.files.iter().map(|e| &e.info).collect::<Vec<_>>(),
        "expiresIn":catalog.expires.saturating_duration_since(Instant::now()).as_secs(),
    })
}

fn opened(entry: &mut Entry) -> Option<serde_json::Value> {
    let downloaded = entry.downloaded.as_mut()?;
    downloaded.used_at = Instant::now();
    Some(json!({"file":entry.info}))
}

fn download_extension(platform: Platform) -> &'static str {
    match platform {
        Platform::Ios => "txt.gz",
        Platform::Android => "csv",
    }
}
