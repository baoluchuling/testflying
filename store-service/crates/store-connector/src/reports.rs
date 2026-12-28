mod csv;

use super::*;
use store_provider::reports::{
    self, Action, AppleInstancePage, AppleInstancesQuery, Command, FileInfo, Query, Request, Scope,
    Segment,
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
    sync::Mutex,
    time::Instant,
};

const CACHE_TTL: Duration = Duration::from_secs(reports::CACHE_SECONDS);
const TRANSFER_IDLE: Duration = Duration::from_secs(120);
const MAX_CATALOGS: usize = 48;
const MAX_STORED: u64 = 256 * 1024 * 1024;
const MAX_CACHED_FILES: usize = 32;

#[derive(Default)]
pub(crate) struct ReportCache {
    work: Arc<Mutex<()>>,
    catalogs: Mutex<Vec<Catalog>>,
    apple_pages: Mutex<Vec<CachedApplePage>>,
}

struct CachedApplePage {
    scope: Scope,
    query: AppleInstancesQuery,
    expires: Instant,
    page: AppleInstancePage,
}

struct Catalog {
    scope: Scope,
    query: Query,
    expires: Instant,
    files: Vec<Entry>,
    refresh_only: bool,
}

struct Entry {
    info: FileInfo,
    segment: Segment,
    downloaded: Option<Downloaded>,
}

struct Downloaded {
    file: File,
    size_bytes: u64,
    expires: Instant,
    used_at: Instant,
}

impl Catalog {
    fn new(scope: Scope, query: Query, files: Vec<Entry>, refresh_only: bool) -> Self {
        Self {
            scope,
            query,
            expires: Instant::now() + CACHE_TTL,
            files,
            refresh_only,
        }
    }

    fn cache_file(&mut self, id: &str, file: File, size_bytes: u64) -> Option<serde_json::Value> {
        let entry = self
            .files
            .iter_mut()
            .find(|entry| entry.info.file_id == id)?;
        let now = Instant::now();
        let expires = now + CACHE_TTL;
        self.expires = expires;
        entry.downloaded = Some(Downloaded {
            file,
            size_bytes,
            expires,
            used_at: now,
        });
        opened(entry)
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
) -> Result<(&'a mut Entry, &'a Query), StoreError> {
    catalogs
        .iter_mut()
        .filter(|catalog| &catalog.scope == scope && catalog.expires > Instant::now())
        .find_map(|catalog| {
            catalog
                .files
                .iter_mut()
                .find(|file| file.info.file_id == id)
                .map(|file| (file, &catalog.query))
        })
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
        if let Ok(mut pages) = self.apple_pages.try_lock() {
            pages.retain(|page| page.expires > Instant::now());
        }
    }

    fn reserve_file(catalogs: &[Catalog], expected: u64) -> Result<u64, StoreError> {
        let mut bytes = 0;
        let mut count = 0;
        for file in catalogs.iter().flat_map(|catalog| &catalog.files) {
            if let Some(downloaded) = &file.downloaded {
                bytes += downloaded.size_bytes;
                count += 1;
            }
        }
        if bytes + expected > MAX_STORED || count >= MAX_CACHED_FILES {
            return Err(busy());
        }
        Ok(MAX_STORED - bytes)
    }
}

impl Executor {
    pub(crate) async fn execute_report(&self, request: Request) -> StoreReply {
        let scope = &request.store_report.scope;
        let operation = match &request.store_report.action {
            Action::List { .. } => "list",
            Action::GoogleStats => "google_stats",
            Action::Refresh { .. } => "refresh",
            Action::AppleInstances { .. } => "instances",
            Action::Open { .. } => "open",
            Action::Read { .. } => "read",
        };
        let result = tokio::time::timeout(Duration::from_secs(110), async {
            let command = self.report_command(&request.store_report);
            if scope.platform == Platform::Android {
                store_provider::diagnostics::report_scope(
                    &request.request_id,
                    &scope.identifier,
                    operation,
                    command,
                )
                .await
            } else {
                command.await
            }
        })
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
        if !self.supports_platform(scope.platform) || self.config.provider.mode != "live" {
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
                self.gateway_for(scope.platform)
                    .account_fingerprint(scope.platform)
                    .as_deref()
                    != Some(fingerprint)
            })
        {
            return Err(StoreError::new(
                409,
                "store_report_account_changed",
                "Store account credentials changed; refresh the app catalog",
            ));
        }
        match &command.action {
            Action::GoogleStats => {
                if scope.platform != Platform::Android {
                    return Err(StoreError::new(
                        422,
                        "invalid_store_report_query",
                        "Android only",
                    ));
                }
                let source = scope.play_source.as_ref().ok_or_else(|| {
                    StoreError::new(
                        409,
                        "google_report_bucket_unconfigured",
                        "Configure the Play Cloud Storage bucket",
                    )
                })?;
                let _work = self.report_cache.work.try_lock().map_err(|_| busy())?;
                let stats = self
                    .gateway_for(Platform::Android)
                    .google_stats(source, &scope.identifier)
                    .await?;
                Ok(json!(stats))
            }
            Action::List { query } => self.list_reports(scope, query.clone(), false).await,
            Action::Refresh { query } => self.list_reports(scope, query.clone(), true).await,
            Action::AppleInstances { query } => {
                self.list_apple_instances(scope, query.clone()).await
            }
            Action::Open { file_id } => self.open_report(scope, file_id).await,
            Action::Read {
                file_id,
                offset,
                length,
            } => self.read_report(scope, file_id, *offset, *length).await,
        }
    }

    async fn list_apple_instances(
        &self,
        scope: &Scope,
        mut query: AppleInstancesQuery,
    ) -> Result<serde_json::Value, StoreError> {
        if scope.platform != Platform::Ios {
            return Err(StoreError::new(
                422,
                "invalid_store_report_query",
                "Apple report instances require the iOS platform",
            ));
        }
        query.validate()?;
        let _work = {
            let mut pages = self.report_cache.apple_pages.lock().await;
            pages.retain(|entry| entry.expires > Instant::now());
            if let Some(entry) = pages
                .iter()
                .find(|entry| &entry.scope == scope && entry.query == query)
            {
                return Ok(json!(entry.page));
            }
            let work = self.report_cache.work.try_lock().map_err(|_| busy())?;
            if pages.len() >= MAX_CATALOGS {
                return Err(busy());
            }
            work
        };
        let app_id = scope
            .apple_app_id
            .as_deref()
            .ok_or_else(reports::unavailable)?;
        let page = self
            .gateway_for(Platform::Ios)
            .apple_report_instances(
                &self.apple_analytics_token()?,
                app_id,
                self.saved_apple_report_request(app_id).as_deref(),
                &query,
            )
            .await?;
        let reply = json!(page);
        self.report_cache
            .apple_pages
            .lock()
            .await
            .push(CachedApplePage {
                scope: scope.clone(),
                query,
                expires: Instant::now() + CACHE_TTL,
                page,
            });
        Ok(reply)
    }

    async fn list_reports(
        &self,
        scope: &Scope,
        mut query: Query,
        refresh: bool,
    ) -> Result<serde_json::Value, StoreError> {
        query.validate(scope.platform)?;
        let _work = {
            let mut catalogs = self.report_cache.catalogs.lock().await;
            let work = self.report_cache.work.try_lock();
            if work.is_ok() {
                ReportCache::prune(&mut catalogs);
            }
            if let Some(catalog) = catalogs.iter().find(|c| {
                !refresh
                    && !c.refresh_only
                    && &c.scope == scope
                    && c.query == query
                    && c.expires > Instant::now()
            }) {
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
                self.gateway_for(Platform::Ios)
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
                store_provider::diagnostics::report_query(
                    &query,
                    self.gateway_for(Platform::Android).google_report_files(
                        source,
                        &scope.identifier,
                        &query,
                    ),
                )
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
                    file_name: match &segment.origin {
                        reports::Origin::Google { name, .. }
                            if query.kind == reports::Kind::GooglePromotion =>
                        {
                            let dimension = if name.ends_with("_overview.csv") {
                                "overview"
                            } else {
                                "promotional_content_id"
                            };
                            format!("google-promotion-{}-{dimension}.csv", query.period)
                        }
                        _ => format!(
                            "{}-{}{}-{}.{extension}",
                            query.kind.slug(),
                            query.period,
                            granularity,
                            index + 1
                        ),
                    },
                    size_bytes: segment.size,
                    origin: segment.origin.clone(),
                },
                segment,
                downloaded: None,
            })
            .collect();
        let catalog = Catalog::new(scope.clone(), query, files, refresh);
        let reply = catalog_response(&catalog);
        self.report_cache.catalogs.lock().await.push(catalog);
        Ok(reply)
    }

    async fn open_report(&self, scope: &Scope, id: &str) -> Result<serde_json::Value, StoreError> {
        {
            let mut catalogs = self.report_cache.catalogs.lock().await;
            if let Some(reply) = opened(find(&mut catalogs, scope, id)?.0) {
                return Ok(reply);
            }
        }
        let work = self
            .report_cache
            .work
            .clone()
            .try_lock_owned()
            .map_err(|_| busy())?;
        let (segment, query, cache_space) = {
            let mut catalogs = self.report_cache.catalogs.lock().await;
            ReportCache::prune(&mut catalogs);
            let (file, query) = find(&mut catalogs, scope, id)?;
            if let Some(reply) = opened(file) {
                return Ok(reply);
            }
            let segment = file.segment.clone();
            let query = query.clone();
            let cache_space = ReportCache::reserve_file(&catalogs, segment.size)?;
            (segment, query, cache_space)
        };
        let apple_token = (scope.platform == Platform::Ios)
            .then(|| self.apple_analytics_token())
            .transpose()?;
        let mut file = File::from_std(tempfile::tempfile().map_err(|_| reports::local_error())?);
        let gateway = self.gateway_for(scope.platform);
        let stage = gateway.stage_report(scope, &segment, apple_token.as_deref(), &mut file);
        if scope.platform == Platform::Android {
            store_provider::diagnostics::report_query(&query, stage).await?;
        } else {
            stage.await?;
        }
        let (file, size_bytes, _work) = if scope.platform == Platform::Android {
            let source = file.into_std().await;
            tokio::task::spawn_blocking(move || {
                let (file, size_bytes) = csv::normalize(source, segment.size, cache_space)?;
                let (file, size_bytes) = if query.kind == reports::Kind::GoogleClicksByLanguage {
                    csv::clicks_by_language(file, query.language.as_deref(), cache_space)?
                } else {
                    (file, size_bytes)
                };
                Ok::<_, StoreError>((File::from_std(file), size_bytes, work))
            })
            .await
            .map_err(|_| reports::local_error())??
        } else {
            (file, segment.size, work)
        };
        let mut catalogs = self.report_cache.catalogs.lock().await;
        // A valid reference can expire while its upstream download is in progress.
        // The active preparation lock keeps the catalog around until staging completes.
        let catalog = catalogs
            .iter_mut()
            .find(|catalog| {
                &catalog.scope == scope && catalog.files.iter().any(|file| file.info.file_id == id)
            })
            .ok_or_else(reports::unavailable)?;
        catalog
            .cache_file(id, file, size_bytes)
            .ok_or_else(reports::unavailable)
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
        let size_bytes = entry
            .downloaded
            .as_ref()
            .map_or(entry.info.size_bytes, |file| file.size_bytes);
        if length == 0
            || length > reports::CHUNK
            || offset
                .checked_add(u64::from(length))
                .is_none_or(|end| end > size_bytes)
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
            json!({"fileId":id,"sizeBytes":size_bytes,"offset":offset,"data":upload::encode_chunk(&bytes)}),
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
    Some(json!({"file":FileInfo {
        size_bytes: downloaded.size_bytes,
        ..entry.info.clone()
    }}))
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
    use flate2::{write::GzEncoder, Compression};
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
            instance_id: None,
            language: None,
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
        Catalog::new(scope, query, files, false)
    }

    fn cache_file(catalog: &mut Catalog) {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"abc").unwrap();
        let id = catalog.files[0].info.file_id.clone();
        let size_bytes = catalog.files[0].info.size_bytes;
        catalog
            .cache_file(&id, File::from_std(file), size_bytes)
            .unwrap();
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn refresh_queries_apple_and_opens_a_new_file_without_replacing_the_regular_cache() {
        use axum::{routing::get, Json, Router};
        use p256::pkcs8::{EncodePrivateKey, LineEnding};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("connector.json");
        std::fs::write(&config_path, "{}").unwrap();
        let key_path = dir.path().join("fixture.p8");
        let key = p256::SecretKey::from_slice(&[7; 32]).unwrap();
        std::fs::write(
            &key_path,
            key.to_pkcs8_pem(LineEnding::LF).unwrap().as_bytes(),
        )
        .unwrap();
        let list_calls = Arc::new(AtomicUsize::new(0));
        let open_calls = Arc::new(AtomicUsize::new(0));
        let upstream = Router::new()
            .route(
                "/v1/apps/123/analyticsReportRequests",
                get(|| async { Json(json!({"data":[{"id":"ongoing","attributes":{}}]})) }),
            )
            .route(
                "/v1/analyticsReportRequests/ongoing/reports",
                get({
                    let list_calls = list_calls.clone();
                    move || async move {
                        list_calls.fetch_add(1, Ordering::Relaxed);
                        Json(json!({"data":[{"id":"report","attributes":{"name":"App Store Discovery and Engagement Standard"}}]}))
                    }
                }),
            )
            .route(
                "/v1/analyticsReports/report/instances",
                get(|| async {
                    Json(json!({"data":[{"id":"instance","attributes":{
                        "processingDate":"2026-12-16","granularity":"DAILY"
                    }}]}))
                }),
            )
            .route(
                "/v1/analyticsReportInstances/instance/segments",
                get(|| async {
                    Json(json!({"data":[{"id":"fresh-segment","attributes":{
                        "sizeInBytes":3,"checksum":"900150983cd24fb0d6963f7d28e17f72"
                    }}]}))
                }),
            )
            .route(
                "/v1/analyticsReportSegments/fresh-segment",
                get({
                    let open_calls = open_calls.clone();
                    move || async move {
                        open_calls.fetch_add(1, Ordering::Relaxed);
                        StatusCode::NOT_FOUND
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, upstream).await.unwrap();
        });
        let executor = Executor::new(
            serde_json::from_value(json!({
                "connectorId":"refresh-reports-test", "token":"fixture-token-0123456789",
                "messageKey":"01".repeat(32), "uploadKey":"02".repeat(32),
                "serverUrl":"http://127.0.0.1:1", "platformMode":"ios",
                "provider":{"appleBaseUrl":upstream_url,"appleIssuerId":"fixture-issuer",
                    "appleKeyId":"fixtureKey","applePrivateKeyPath":key_path}
            }))
            .unwrap(),
        )
        .unwrap();
        executor
            .report_config
            .configure(&config_path, &executor.config.connector_id);
        let mut cached = catalog(Platform::Ios, "com.example.refresh", Some(3));
        cached.scope.apple_app_id = Some("123".into());
        cache_file(&mut cached);
        let scope = cached.scope.clone();
        let query = cached.query.clone();
        let old_id = cached.files[0].info.file_id.clone();
        executor.report_cache.catalogs.lock().await.push(cached);
        let hit = executor
            .list_reports(&scope, query.clone(), false)
            .await
            .unwrap();
        assert_eq!(hit["files"][0]["fileId"], old_id);
        assert_eq!(list_calls.load(Ordering::Relaxed), 0);

        let fresh = executor
            .list_reports(&scope, query.clone(), true)
            .await
            .unwrap();
        let fresh_id = fresh["files"][0]["fileId"].as_str().unwrap();
        assert_ne!(fresh_id, old_id);
        assert_eq!(fresh["files"][0]["origin"]["segment"], "fresh-segment");
        assert_eq!(list_calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            executor
                .open_report(&scope, fresh_id)
                .await
                .unwrap_err()
                .status,
            404,
        );
        assert_eq!(open_calls.load(Ordering::Relaxed), 1);

        let again = executor
            .list_reports(&scope, query.clone(), true)
            .await
            .unwrap();
        assert_ne!(again["files"][0]["fileId"], fresh_id);
        assert_eq!(list_calls.load(Ordering::Relaxed), 2);
        let still_cached = executor.list_reports(&scope, query, false).await.unwrap();
        assert_eq!(still_cached["files"][0]["fileId"], old_id);
        assert!(executor.open_report(&scope, &old_id).await.is_ok());
        assert_eq!(list_calls.load(Ordering::Relaxed), 2);
        assert_eq!(open_calls.load(Ordering::Relaxed), 1);
        server.abort();
        let _ = server.await;
    }

    #[tokio::test(start_paused = true)]
    async fn both_platforms_reuse_lists_and_files_for_six_hours() {
        let executor = executor();
        let apple = catalog(Platform::Ios, "com.example.report", None).scope;
        let instances_query = AppleInstancesQuery {
            kind: Kind::AppleDownloadsDetailed,
            processing_dates: Vec::new(),
            granularities: Vec::new(),
            limit: 50,
            cursor: None,
        };
        executor
            .report_cache
            .apple_pages
            .lock()
            .await
            .push(CachedApplePage {
                scope: apple.clone(),
                query: instances_query.clone(),
                expires: Instant::now() + CACHE_TTL,
                page: AppleInstancePage::default(),
            });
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
        tokio::time::advance(Duration::from_secs(359 * 60)).await;
        assert_eq!(
            executor
                .list_apple_instances(&apple, instances_query)
                .await
                .unwrap()["instances"],
            json!([])
        );
        for (empty, report, query) in &catalog_keys {
            let cached = executor
                .list_reports(empty, query.clone(), false)
                .await
                .unwrap();
            assert_eq!(cached["files"], json!([]));
            let cached = executor
                .list_reports(report, query.clone(), false)
                .await
                .unwrap();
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
        assert!(executor.report_cache.apple_pages.lock().await.is_empty());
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
    async fn android_cache_keeps_object_size_and_reads_decoded_csv() {
        let executor = executor();
        let expected = b"Date,Count\n2026-11-17,42\n";
        let mut writer = GzEncoder::new(tempfile::tempfile().unwrap(), Compression::default());
        writer.write_all(expected).unwrap();
        let compressed = writer.finish().unwrap();
        let source_size = compressed.metadata().unwrap().len();
        let (csv, size_bytes) = csv::normalize(compressed, source_size, MAX_STORED).unwrap();
        assert_eq!(size_bytes, expected.len() as u64);
        assert_ne!(source_size, size_bytes);

        let id = "com.example.decoded";
        let mut cached = catalog(Platform::Android, id, Some(source_size));
        let scope = cached.scope.clone();
        let initial = cached
            .cache_file(id, File::from_std(csv), size_bytes)
            .unwrap();
        assert_eq!(initial["file"]["sizeBytes"], size_bytes);
        assert_eq!(
            catalog_response(&cached)["files"][0]["sizeBytes"],
            source_size
        );
        assert_eq!(
            ReportCache::reserve_file(std::slice::from_ref(&cached), 0).unwrap(),
            MAX_STORED - size_bytes
        );
        executor.report_cache.catalogs.lock().await.push(cached);

        tokio::time::advance(Duration::from_secs(359 * 60)).await;
        let opened = executor.open_report(&scope, id).await.unwrap();
        assert_eq!(opened["file"]["sizeBytes"], size_bytes);
        let chunk = executor
            .read_report(&scope, id, 0, expected.len() as u32)
            .await
            .unwrap();
        assert_eq!(chunk["sizeBytes"], size_bytes);
        assert_eq!(chunk["data"], upload::encode_chunk(expected));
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
            .list_reports(&miss.scope, miss.query, false)
            .await
            .unwrap_err();
        assert_eq!(error.code, "store_report_busy");
        let error = executor
            .open_report(&uncached_file, &uncached_file.identifier)
            .await
            .unwrap_err();
        assert_eq!(error.code, "store_report_busy");
        assert!(executor.list_reports(&cached, query, false).await.is_ok());
        assert!(executor
            .open_report(&cached, &cached.identifier)
            .await
            .is_ok());
    }
}
