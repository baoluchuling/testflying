use super::*;
use store_provider::reports::{self, Action, Command, FileInfo, Query, Request, Scope, Segment};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
    sync::Mutex,
    time::Instant,
};

const CACHE_TTL: Duration = Duration::from_secs(3600);
const TRANSFER_IDLE: Duration = Duration::from_secs(120);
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
    expires: Instant,
    used_at: Instant,
}

impl Catalog {
    fn new(scope: Scope, query: Query, files: Vec<Entry>) -> Self {
        Self {
            scope,
            query,
            expires: Instant::now() + CACHE_TTL,
            files,
        }
    }

    fn cache_file(&mut self, id: &str, file: File) -> Option<&FileInfo> {
        let entry = self
            .files
            .iter_mut()
            .find(|entry| entry.info.file_id == id)?;
        let now = Instant::now();
        let expires = now + CACHE_TTL;
        self.expires = expires;
        entry.downloaded = Some(Downloaded {
            file,
            expires,
            used_at: now,
        });
        Some(&entry.info)
    }
}

impl Downloaded {
    fn transfer_active(&self, now: Instant) -> bool {
        now.duration_since(self.used_at) < TRANSFER_IDLE
    }

    fn reusable(&self, now: Instant) -> bool {
        self.expires > now || self.transfer_active(now)
    }
}

fn busy() -> StoreError {
    StoreError::new(
        409,
        "store_report_busy",
        "Store Connector is fetching a report or its report cache is full; retry later",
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
                        .is_some_and(|d| d.transfer_active(now))
                })
        });
        for file in catalogs.iter_mut().flat_map(|catalog| &mut catalog.files) {
            if file.downloaded.as_ref().is_some_and(|d| !d.reusable(now)) {
                file.downloaded = None;
            }
        }
    }

    pub(crate) fn maintenance(&self) {
        if let (Ok(_work), Ok(mut catalogs)) = (self.work.try_lock(), self.catalogs.try_lock()) {
            Self::prune(&mut catalogs);
        }
    }

    fn reserve_file(catalogs: &[Catalog], expected: u64) -> Result<(), StoreError> {
        let mut bytes = 0;
        let mut count = 0;
        for file in catalogs.iter().flat_map(|catalog| &catalog.files) {
            if file.downloaded.is_some() {
                bytes += file.info.size_bytes;
                count += 1;
            }
        }
        if bytes + expected > MAX_STORED || count >= MAX_CACHED_FILES {
            return Err(busy());
        }
        Ok(())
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
        let _work = {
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
            let work = work.map_err(|_| busy())?;
            if catalogs.len() >= MAX_CATALOGS {
                return Err(busy());
            }
            work
        };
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
        let catalog = Catalog::new(scope.clone(), query, files);
        let reply = catalog_response(&catalog);
        self.report_cache.catalogs.lock().await.push(catalog);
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
            ReportCache::prune(&mut catalogs);
            let file = find(&mut catalogs, scope, id)?;
            if let Some(reply) = opened(file) {
                return Ok(reply);
            }
            let segment = file.segment.clone();
            ReportCache::reserve_file(&catalogs, segment.size)?;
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
        let catalog = catalogs
            .iter_mut()
            .find(|catalog| {
                &catalog.scope == scope && catalog.files.iter().any(|file| file.info.file_id == id)
            })
            .ok_or_else(reports::unavailable)?;
        let info = catalog
            .cache_file(id, file)
            .ok_or_else(reports::unavailable)?;
        Ok(json!({"file":info}))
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
        if !downloaded.transfer_active(Instant::now()) {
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
    let now = Instant::now();
    if !downloaded.reusable(now) {
        return None;
    }
    downloaded.used_at = now;
    Some(json!({"file":entry.info}))
}

fn download_extension(platform: Platform) -> &'static str {
    match platform {
        Platform::Ios => "txt.gz",
        Platform::Android => "csv",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reports::{Kind, Origin};
    use std::io::Write;

    fn executor() -> Arc<Executor> {
        Executor::new(
            serde_json::from_value(json!({
                "connectorId": "cache-tests",
                "token": "fixture-token-0123456789",
                "messageKey": "01".repeat(32),
                "uploadKey": "02".repeat(32),
                "serverUrl": "http://127.0.0.1:1",
                "provider": {"mode": "mock"}
            }))
            .unwrap(),
        )
        .unwrap()
    }

    fn catalog(platform: Platform, identifier: &str, size: Option<u64>) -> Catalog {
        let scope = Scope {
            account_id: "test-account".into(),
            platform,
            identifier: identifier.into(),
            apple_app_id: None,
            account_fingerprint: None,
            play_source: None,
        };
        let (kind, period, origin) = match platform {
            Platform::Ios => (
                Kind::AppleDiscovery,
                "2026-12-16",
                Origin::Apple {
                    segment: "test-segment".into(),
                    checksum: "test-checksum".into(),
                },
            ),
            Platform::Android => (
                Kind::GoogleConversionCountry,
                "2026-12",
                Origin::Google {
                    name: "stats/test.csv".into(),
                    generation: "1".into(),
                },
            ),
        };
        let mut query = Query {
            kind,
            period: period.into(),
            granularity: None,
        };
        query.validate(platform).unwrap();
        let files = size
            .map(|size| Entry {
                info: FileInfo {
                    file_id: identifier.into(),
                    file_name: "report".into(),
                    size_bytes: size,
                    origin: origin.clone(),
                },
                segment: Segment { origin, size },
                downloaded: None,
            })
            .into_iter()
            .collect();
        Catalog::new(scope, query, files)
    }

    fn cache_file(catalog: &mut Catalog) {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"abc").unwrap();
        let id = catalog.files[0].info.file_id.clone();
        catalog.cache_file(&id, File::from_std(file)).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn both_platforms_reuse_lists_and_files_through_the_hour() {
        let executor = executor();
        let mut catalog_keys = Vec::new();
        for platform in [Platform::Ios, Platform::Android] {
            let empty = catalog(platform, "com.example.empty", None);
            let mut report = catalog(platform, "com.example.report", Some(3));
            cache_file(&mut report);
            catalog_keys.push((
                empty.scope.clone(),
                report.scope.clone(),
                report.query.clone(),
            ));
            executor
                .report_cache
                .catalogs
                .lock()
                .await
                .extend([empty, report]);
        }
        tokio::time::advance(Duration::from_secs(59 * 60)).await;
        for (empty, report, query) in &catalog_keys {
            let cached = executor.list_reports(empty, query.clone()).await.unwrap();
            assert_eq!(cached["files"], json!([]));
            let cached = executor.list_reports(report, query.clone()).await.unwrap();
            assert_eq!(cached["files"][0]["fileId"], report.identifier);
            assert!(executor
                .open_report(report, &report.identifier)
                .await
                .is_ok());
            let chunk = executor
                .read_report(report, &report.identifier, 0, 3)
                .await
                .unwrap();
            assert_eq!(chunk["data"], upload::encode_chunk(b"abc"));
        }
        tokio::time::advance(Duration::from_secs(60)).await;
        executor.report_cache.maintenance();
        for (_, report, _) in &catalog_keys {
            let error = executor
                .open_report(report, &report.identifier)
                .await
                .unwrap_err();
            assert_eq!(error.code, reports::unavailable().code);
            assert!(executor
                .read_report(report, &report.identifier, 0, 3)
                .await
                .is_ok());
        }
        tokio::time::advance(TRANSFER_IDLE).await;
        executor.report_cache.maintenance();
        assert!(executor.report_cache.catalogs.lock().await.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn cache_pressure_preserves_valid_entries() {
        let executor = executor();
        let mut catalogs = executor.report_cache.catalogs.lock().await;
        for index in 0..MAX_CATALOGS {
            let id = format!("com.example.app{index}");
            let mut report = catalog(Platform::Android, &id, Some(MAX_STORED / 2));
            if index < 2 {
                cache_file(&mut report);
            }
            catalogs.push(report);
        }
        let cached = catalogs[0].scope.clone();
        let uncached_file = catalogs[2].scope.clone();
        let query = catalogs[0].query.clone();
        drop(catalogs);
        tokio::time::advance(Duration::from_secs(30 * 60)).await;

        let miss = catalog(Platform::Ios, "com.example.miss", None);
        let error = executor
            .list_reports(&miss.scope, miss.query)
            .await
            .unwrap_err();
        assert_eq!(error.code, "store_report_busy");
        let error = executor
            .open_report(&uncached_file, &uncached_file.identifier)
            .await
            .unwrap_err();
        assert_eq!(error.code, "store_report_busy");
        assert!(executor.list_reports(&cached, query).await.is_ok());
        assert!(executor
            .open_report(&cached, &cached.identifier)
            .await
            .is_ok());
    }
}
