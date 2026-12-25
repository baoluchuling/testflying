//! Credential-local store implementation shared by both Connector transports.
mod apple;
mod apple_image_upload;
mod apple_images;
pub mod assets;
pub mod binary;
pub mod catalog;
pub mod diagnostics;
mod firebase;
mod google;
mod google_binary;
mod multilocale;
pub use multilocale::is_multilocale_sync;
mod image_query;
mod images;
pub mod reports;
mod reviews;
#[cfg(test)]
mod store_content_tests;
pub mod upgrade_logs;
mod upstream_error;
mod validation;

use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use reqwest::{Client, Method, Response, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    fmt,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use store_protocol::{Operation, Platform, StoreError, StoreRequest};
use tokio::sync::Mutex;

type Result<T> = std::result::Result<T, StoreError>;

fn selected_release_notes(payload: &Value) -> Option<&Value> {
    scopes(payload, "release_notes", true)
        .then(|| payload["metadata"].get("releaseNotes"))
        .flatten()
}

/// True only for version notes selected for writing, including localization batches.
pub fn includes_release_notes(request: &StoreRequest) -> bool {
    if !matches!(
        request.operation,
        Operation::Sync | Operation::StartStoreImageSync
    ) || s(&request.payload, "operation") != "update_app_metadata"
    {
        return false;
    }
    if is_multilocale_sync(request) {
        arr(&request.payload, "localizations")
            .iter()
            .any(|item| selected_release_notes(item).is_some())
    } else {
        selected_release_notes(&request.payload).is_some()
    }
}
tokio::task_local! { static IMAGE_EXECUTION: (); }

fn mutation_error(mut error: StoreError, mutation: bool) -> StoreError {
    if mutation && IMAGE_EXECUTION.try_with(|_| ()).is_ok() {
        error.outcome_unknown = true;
    }
    error
}

async fn mutation_json(response: Response, mutation: bool) -> Result<Value> {
    // An explicit HTTP rejection is known; a lost/malformed successful response is not.
    let successful = response.status().is_success();
    bounded_json(response)
        .await
        .map_err(|error| mutation_error(error, mutation && successful))
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderConfig {
    pub mode: String,
    pub apple_issuer_id: Option<String>,
    pub apple_key_id: Option<String>,
    pub apple_private_key_path: Option<String>,
    pub google_service_account_path: Option<String>,
    pub apple_base_url: String,
    pub google_base_url: String,
    pub google_reporting_base_url: String,
    pub google_firebase_base_url: String,
    pub google_upload_base_url: String,
    pub google_token_url: String,
    pub store_proxy_url: Option<String>,
}
impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            mode: "live".into(),
            apple_issuer_id: None,
            apple_key_id: None,
            apple_private_key_path: None,
            google_service_account_path: None,
            apple_base_url: "https://api.appstoreconnect.apple.com".into(),
            google_base_url: "https://androidpublisher.googleapis.com".into(),
            google_reporting_base_url: "https://playdeveloperreporting.googleapis.com".into(),
            google_firebase_base_url: "https://firebase.googleapis.com".into(),
            google_upload_base_url: "https://androidpublisher.googleapis.com".into(),
            google_token_url: "https://oauth2.googleapis.com/token".into(),
            store_proxy_url: None,
        }
    }
}
impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("mode", &self.mode)
            .field("apple_configured", &self.apple_private_key_path.is_some())
            .field(
                "google_configured",
                &self.google_service_account_path.is_some(),
            )
            .finish_non_exhaustive()
    }
}
#[derive(Clone)]
pub struct Gateway {
    inner: Arc<Inner>,
}
struct Inner {
    log: Option<Arc<diagnostics::Log>>,
    assets: Option<Arc<assets::AssetStore>>,
    binary_assets: Option<Arc<assets::AssetStore>>,
    config: ProviderConfig,
    client: Client,
    apple_key: Option<EncodingKey>,
    google: Option<GoogleAccount>,
    apple_token: Mutex<Option<(String, u64)>>,
    google_token: Mutex<Option<(String, u64)>>,
    google_reporting_token: Mutex<Option<(String, u64)>>,
    google_firebase_token: Mutex<Option<(String, u64)>>,
    google_storage_token: Mutex<Option<(String, u64)>>,
    limits: Mutex<Limits>,
}
struct GoogleAccount {
    email: String,
    key: EncodingKey,
}
struct Limits {
    events: HashMap<String, VecDeque<Instant>>,
    apple_max: usize,
    apple_window: Duration,
}

impl Gateway {
    /// Attach the separate package pool before sharing this Gateway.
    pub fn with_binary_assets(mut self, assets: Arc<assets::AssetStore>) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("Gateway is not shared during setup")
            .binary_assets = Some(assets);
        self
    }
    pub fn new(config: ProviderConfig) -> Result<Self> {
        Self::with_assets(config, None)
    }

    pub fn with_assets(
        config: ProviderConfig,
        assets: Option<Arc<assets::AssetStore>>,
    ) -> Result<Self> {
        Self::with_log(config, assets, None)
    }

    pub fn with_log(
        config: ProviderConfig,
        assets: Option<Arc<assets::AssetStore>>,
        log: Option<Arc<diagnostics::Log>>,
    ) -> Result<Self> {
        Self::with_credentials(config, assets, log, None, None)
    }

    /// Construct a candidate from node-local credential bytes before persisting them.
    pub fn with_credentials(
        config: ProviderConfig,
        assets: Option<Arc<assets::AssetStore>>,
        log: Option<Arc<diagnostics::Log>>,
        apple: Option<&[u8]>,
        google: Option<&[u8]>,
    ) -> Result<Self> {
        if !matches!(config.mode.as_str(), "live" | "mock") {
            return Err(invalid("mode must be live or mock"));
        }
        for endpoint in [
            &config.apple_base_url,
            &config.google_base_url,
            &config.google_reporting_base_url,
            &config.google_firebase_base_url,
            &config.google_upload_base_url,
            &config.google_token_url,
        ] {
            let url = Url::parse(endpoint).map_err(|_| invalid("Invalid upstream endpoint"))?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return Err(invalid(
                    "Upstream endpoints must be HTTP(S) URLs without credentials",
                ));
            }
        }
        let firebase_url = Url::parse(&config.google_firebase_base_url)
            .map_err(|_| invalid("Invalid Firebase endpoint"))?;
        if firebase_url.query().is_some()
            || firebase_url.fragment().is_some()
            || !matches!(firebase_url.path(), "" | "/")
        {
            return Err(invalid("Firebase endpoint must be an HTTP(S) origin"));
        }
        let mut builder = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never());
        if let Some(proxy) = &config.store_proxy_url {
            builder = builder
                .proxy(reqwest::Proxy::all(proxy).map_err(|_| invalid("Invalid store proxy"))?);
        }
        let key_bytes = |inline: Option<&[u8]>, path: Option<&str>| {
            if let Some(inline) = inline {
                return Ok(Some(inline.to_vec()));
            }
            path.map(|path| {
                std::fs::read(path).map_err(|_| credential("Cannot read shop credential"))
            })
            .transpose()
        };
        let apple_key = key_bytes(apple, config.apple_private_key_path.as_deref())?
            .map(|raw| {
                EncodingKey::from_ec_pem(&raw)
                    .map_err(|_| credential("Apple private key must be P-256 PKCS8 PEM"))
            })
            .transpose()?;
        let google = key_bytes(google, config.google_service_account_path.as_deref())?
            .map(|raw| -> Result<GoogleAccount> {
                let value: Value = serde_json::from_slice(&raw)
                    .map_err(|_| credential("Invalid Google service account JSON"))?;
                let email = s(&value, "client_email");
                if email.is_empty() {
                    return Err(credential("Google service account requires client_email"));
                }
                let key = EncodingKey::from_rsa_pem(s(&value, "private_key").as_bytes())
                    .map_err(|_| credential("Google private key must be RSA PEM"))?;
                Ok(GoogleAccount {
                    email: email.into(),
                    key,
                })
            })
            .transpose()?;
        let client = builder
            .build()
            .map_err(|_| invalid("Cannot configure store HTTP client"))?;
        Ok(Self {
            inner: Arc::new(Inner {
                log,
                assets,
                binary_assets: None,
                config,
                client,
                apple_key,
                google,
                apple_token: Mutex::new(None),
                google_token: Mutex::new(None),
                google_reporting_token: Mutex::new(None),
                google_firebase_token: Mutex::new(None),
                google_storage_token: Mutex::new(None),
                limits: Mutex::new(Limits {
                    events: HashMap::new(),
                    apple_max: 2880,
                    apple_window: Duration::from_secs(3600),
                }),
            }),
        })
    }
    pub async fn verify_shop_access(&self, platform: Platform, app: &str) -> Result<()> {
        if platform == Platform::Ios && app.is_empty() {
            let response = self.apple(Method::GET, "/v1/apps?limit=1", None).await?;
            return response["data"]
                .as_array()
                .map(|_| ())
                .ok_or_else(|| upstream("Invalid Apple application list"));
        }
        let request = StoreRequest {
            request_id: "verify-shop-access".into(),
            platform,
            bundle_identifier: app.to_owned(),
            operation: Operation::StoreReviews,
            payload: json!({"pageSize":1}),
        };
        request.validate()?;
        self.execute(&request).await.map(|_| ())
    }
    pub async fn execute(&self, request: &StoreRequest) -> Result<Value> {
        diagnostics::scope(request, self.execute_inner(request)).await
    }
    pub async fn execute_with_assets(
        &self,
        request: &StoreRequest,
        lease: assets::AssetLease,
    ) -> Result<Value> {
        // This scope owns the pinned files through actual vendor execution, even after caller loss.
        let _lease = lease;
        IMAGE_EXECUTION
            .scope(
                (),
                diagnostics::scope(request, self.execute_claimed(request)),
            )
            .await
    }
    async fn execute_inner(&self, request: &StoreRequest) -> Result<Value> {
        validate_request(request)?;
        if binary::is_request(request) {
            let store = self
                .inner
                .binary_assets
                .as_ref()
                .ok_or_else(|| invalid("Package uploads unavailable"))?;
            return self
                .execute_with_assets(request, store.claim(request)?)
                .await;
        }
        let uses_assets = request.operation == Operation::Sync
            && (scopes(&request.payload, "store_images", false) || is_multilocale_sync(request));
        let _assets = if uses_assets {
            if let Some(store) = &self.inner.assets {
                Some(store.claim(request)?)
            } else {
                if !assets::asset_ids(&request.payload).is_empty() {
                    return Err(invalid(
                        "Uploaded assets are not available on this Connector",
                    ));
                }
                None
            }
        } else {
            None
        };
        self.execute_claimed(request).await
    }
    async fn execute_claimed(&self, request: &StoreRequest) -> Result<Value> {
        validate_request(request)?;
        if self.inner.config.mode == "mock" {
            return self.mock(request);
        }
        let filters = if request.operation == Operation::StoreReviews {
            Some(reviews::Filters::parse(&request.payload)?)
        } else {
            None
        };
        let mut response = match request.platform {
            Platform::Ios => self.apple_execute(request).await,
            Platform::Android => self.google_execute(request).await,
        }?;
        if let Some(filters) = filters {
            filters.apply(&mut response);
        }
        Ok(response)
    }
    fn mock(&self, r: &StoreRequest) -> Result<Value> {
        if binary::is_request(r) {
            binary::input(r)?;
            return Ok(succeeded(
                json!({"mock":true,"track":binary::TRACK,"releaseStatus":"draft","versionCode":"1","submittedForReview":false}),
            ));
        }
        Ok(match r.operation {
            Operation::Preflight => preflight(true, None, "mock", true),
            Operation::SupportedLocales => json!({"locales":["en-US", "zh-Hans"]}),
            Operation::StoreListings => json!({"listings":[]}),
            Operation::StoreImages => json!({"locales":[]}),
            Operation::StoreReleases => json!({"releases":[]}),
            Operation::CreateStoreRelease => {
                json!({"release":{"id":"mock-version","versionString":r.payload["versionString"],"state":"PREPARE_FOR_SUBMISSION","editable":true,"isLatest":true}})
            }
            Operation::StoreReviews => json!({"reviews":[]}),
            Operation::ReplyToStoreReview => {
                json!({"reply":{"reviewId":r.payload["reviewId"],"text":r.payload["replyText"]}})
            }
            Operation::CustomProductPages => json!({"customProductPages":[],"nextPageToken":""}),
            Operation::InAppEvents => json!({"events":[],"nextPageToken":""}),
            Operation::ProductPageOptimizations => json!({"experiments":[]}),
            Operation::CreateProductPageOptimization => {
                json!({"experiment":{"id":"mock-experiment","name":r.payload["name"],"treatments":[]}})
            }
            Operation::Sync => succeeded(json!({"mock":true})),
            Operation::StartStoreImageSync
            | Operation::StoreImageSyncStatus
            | Operation::UploadStart
            | Operation::UploadChunk
            | Operation::UploadFinish
            | Operation::UploadAbort => {
                return Err(invalid("Uploads must be handled by the Connector"))
            }
        })
    }
    async fn limit(&self, platform: Platform) -> Result<()> {
        let mut limits = self.inner.limits.lock().await;
        let (key, max, window) = match platform {
            Platform::Ios => ("apple", limits.apple_max, limits.apple_window),
            Platform::Android => ("google", 200, Duration::from_secs(60)),
        };
        let now = Instant::now();
        let events = limits.events.entry(key.into()).or_default();
        while events
            .front()
            .is_some_and(|at| now.duration_since(*at) >= window)
        {
            events.pop_front();
        }
        if events.len() >= max {
            return Err(StoreError::new(
                429,
                "store_rate_limited",
                "Store API rate limit reached; retry later",
            ));
        }
        events.push_back(now);
        Ok(())
    }
    async fn token(&self, platform: Platform) -> Result<String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| credential("Invalid system clock"))?
            .as_secs();
        let cache = if platform == Platform::Ios {
            &self.inner.apple_token
        } else {
            &self.inner.google_token
        };
        let mut cached = cache.lock().await;
        if let Some((token, expires)) = &*cached {
            if now + 60 < *expires {
                return Ok(token.clone());
            }
        }
        let (token, expiry) = if platform == Platform::Ios {
            let key = self
                .inner
                .apple_key
                .as_ref()
                .ok_or_else(|| credential("Apple credentials are not configured"))?;
            let issuer = self
                .inner
                .config
                .apple_issuer_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| credential("Apple issuer ID is required"))?;
            let kid = self
                .inner
                .config
                .apple_key_id
                .clone()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| credential("Apple key ID is required"))?;
            let mut header = Header::new(Algorithm::ES256);
            header.kid = Some(kid);
            (
                encode(
                    &header,
                    &json!({"iss":issuer,"iat":now,"exp":now+1200,"aud":"appstoreconnect-v1"}),
                    key,
                )
                .map_err(|_| credential("Cannot sign Apple token"))?,
                now + 1200,
            )
        } else {
            let account = self
                .inner
                .google
                .as_ref()
                .ok_or_else(|| credential("Google credentials are not configured"))?;
            let assertion = encode(&Header::new(Algorithm::RS256), &json!({"iss":account.email,
                "scope":"https://www.googleapis.com/auth/androidpublisher", "aud":self.inner.config.google_token_url,
                "iat":now,"exp":now+3600}), &account.key).map_err(|_| credential("Cannot sign Google assertion"))?;
            let request = self
                .inner
                .client
                .post(&self.inner.config.google_token_url)
                .form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                    ("assertion", &assertion),
                ]);
            let response = self
                .send_logged(request, Some(Platform::Android), "oauth_token")
                .await?;
            let value = bounded_json(response).await?;
            let token = s(&value, "access_token");
            if token.is_empty() {
                return Err(upstream("Google token response omitted access token"));
            }
            (
                token.to_owned(),
                now.saturating_add(
                    value["expires_in"]
                        .as_u64()
                        .filter(|n| *n > 0)
                        .unwrap_or(3600)
                        .min(86400),
                ),
            )
        };
        *cached = Some((token.clone(), expiry));
        Ok(token)
    }
    async fn api(
        &self,
        platform: Platform,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        self.limit(platform).await?;
        let token = self.token(platform).await?;
        let base = match platform {
            Platform::Ios => &self.inner.config.apple_base_url,
            Platform::Android => &self.inner.config.google_base_url,
        };
        let empty_post = method == Method::POST && body.is_none();
        let mutation = method != Method::GET && method != Method::HEAD;
        let mut request = self
            .inner
            .client
            .request(method, format!("{}{}", base.trim_end_matches('/'), path))
            .bearer_auth(token);
        if let Some(body) = body {
            request = request.json(&body);
        } else if empty_post {
            request = request.header(reqwest::header::CONTENT_LENGTH, 0);
        }
        let step = if path
            .split('?')
            .next()
            .is_some_and(|s| s.ends_with(":commit"))
        {
            "edit_commit"
        } else {
            "store_api"
        };
        let response = self.send_logged(request, Some(platform), step).await?;
        if platform == Platform::Ios {
            if let Some(value) = response
                .headers()
                .get("x-rate-limit")
                .and_then(|v| v.to_str().ok())
            {
                for field in value.split(';') {
                    if let Some(("user-hour-lim", number)) = field
                        .trim()
                        .split_once(':')
                        .map(|(k, v)| (k.trim(), v.trim()))
                    {
                        if let Ok(number) = number.parse::<usize>() {
                            let mut limits = self.inner.limits.lock().await;
                            limits.apple_max = (number.saturating_mul(8) / 10).max(1);
                            limits.apple_window = Duration::from_secs(3600);
                        }
                    }
                }
            }
        }
        mutation_json(response, mutation).await
    }

    async fn send_logged(
        &self,
        builder: reqwest::RequestBuilder,
        platform: Option<Platform>,
        step: &'static str,
    ) -> Result<Response> {
        let request = builder
            .build()
            .map_err(|_| upstream("Cannot build store request"))?;
        let mutation = request.method() != Method::GET
            && request.method() != Method::HEAD
            && !matches!(step, "oauth_token" | "google_report_token");
        let mut guard =
            diagnostics::HttpGuard::start(self.inner.log.clone(), platform, step, &request);
        let result = self.inner.client.execute(request).await;
        guard.finish(&result);
        let mut response = result.map_err(|error| {
            mutation_error(
                upstream("Store request failed"),
                mutation && !error.is_connect(),
            )
        })?;
        if !response.status().is_success() && self.inner.log.is_some() {
            let mut bytes = Vec::new();
            let mut state = "complete";
            loop {
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        let remaining = (64 * 1024usize).saturating_sub(bytes.len());
                        bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                        if chunk.len() > remaining {
                            state = "truncated";
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        state = "incomplete";
                        break;
                    }
                }
            }
            guard.error_response(&bytes, state);
        }
        Ok(response)
    }
}
async fn bounded_json(mut response: Response) -> Result<Value> {
    let status = response.status();
    // Never include upstream bodies, URLs or credentials in errors.
    if !status.is_success() {
        return Err(StoreError::new(
            if status.as_u16() == 429 { 429 } else { 502 },
            "store_upstream_error",
            format!("Store upstream returned HTTP {}", status.as_u16()),
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| upstream("Cannot read store response"))?
    {
        if bytes.len() + chunk.len() > 8 * 1024 * 1024 {
            return Err(upstream("Store response exceeded size limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).map_err(|_| upstream("Invalid store JSON response"))
}
fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}
fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}
fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| invalid(format!("{key} is required")))
}
fn id(v: &Value) -> Result<&str> {
    s(v, "id")
        .is_empty()
        .then(|| upstream("Store response omitted resource ID"))
        .map_or(Ok(s(v, "id")), Err)
}
fn escape(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}
fn query(path: &str, pairs: &[(&str, &str)]) -> String {
    let mut u = Url::parse("http://placeholder.invalid").expect("static URL");
    u.query_pairs_mut().extend_pairs(pairs.iter().copied());
    format!("{path}?{}", u.query().unwrap_or(""))
}
fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::new(422, "invalid_store_payload", message)
}
fn credential(message: impl Into<String>) -> StoreError {
    StoreError::new(503, "store_credentials_unavailable", message)
}
fn upstream(message: impl Into<String>) -> StoreError {
    StoreError::new(502, "store_upstream_error", message)
}
fn preflight(editable: bool, reason: Option<&str>, state: &str, exists: bool) -> Value {
    json!({"canSync":editable,"reasonCode":reason,"message":if editable {"Store content is editable"} else {"Store content is not editable"},
        "storeState":{"versionExists":exists,"editable":editable,"currentStatus":state}})
}
fn succeeded(state: Value) -> Value {
    json!({"status":"succeeded","message":"Store content synchronized","errorCode":null,"errorSummary":null,"storeState":state})
}
fn failed(code: &str, message: &str) -> Value {
    json!({"status":"failed","message":message,"errorCode":code,"errorSummary":message})
}
fn scopes(p: &Value, name: &str, all_text: bool) -> bool {
    let scopes = arr(p, "syncScopes");
    scopes.iter().any(|v| v.as_str() == Some(name))
        || (all_text
            && (scopes.is_empty() || scopes.iter().any(|v| v.as_str() == Some("metadata"))))
}
fn copy_field(
    out: &mut serde_json::Map<String, Value>,
    target: &str,
    source: &Value,
    keys: &[&str],
) -> Result<()> {
    for key in keys {
        if let Some(value) = source.get(key) {
            if !value.is_string() {
                return Err(invalid(format!("{key} must be a string")));
            }
            out.insert(target.into(), value.clone());
            break;
        }
    }
    Ok(())
}

/// Validate caller data without network calls, consuming uploads or reading credentials.
pub fn validate_request(request: &StoreRequest) -> Result<()> {
    request.validate()?;
    if request.operation == Operation::ReplyToStoreReview {
        return reviews::reply_input(request).map(|_| ());
    }
    if matches!(
        request.operation,
        Operation::CustomProductPages | Operation::InAppEvents
    ) {
        if request.platform != Platform::Ios {
            return Err(StoreError::new(
                422,
                "unsupported_platform",
                "This store list requires iOS",
            ));
        }
        if request
            .payload
            .get("pageSize")
            .is_some_and(|v| !v.as_u64().is_some_and(|n| (1..=50).contains(&n)))
            || request
                .payload
                .get("pageToken")
                .is_some_and(|v| !v.as_str().is_some_and(reports::apple_cursor_is_valid))
        {
            return Err(invalid(
                "Use pageSize 1–50 and a pageToken from the list response",
            ));
        }
    }
    if binary::is_request(request) {
        return binary::input(request).map(|_| ());
    }
    if request.operation == Operation::StartStoreImageSync {
        if !request.is_image_only_sync() && !is_multilocale_sync(request) {
            return Err(invalid(
                "Async sync requires image-only content or an explicit localization batch",
            ));
        }
        if request.platform == Platform::Android
            && request.payload["operation"] == "update_marketing_page"
        {
            return Err(StoreError::new(
                422,
                "google_marketing_page_unsupported",
                "Marketing pages require iOS",
            ));
        }
        let mut normalized = request.clone();
        normalized.operation = Operation::Sync;
        return validation::validate(&normalized);
    }
    if request.operation == Operation::StoreImageSyncStatus {
        return Err(invalid("Image job status must be handled by the Connector"));
    }
    validation::validate(request)
}

#[cfg(test)]
mod image_exchange_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn lost_mutation_headers_or_body_are_uncertain_only_in_image_execution() {
        for (method, image_execution, partial_body, expected_unknown) in [
            (Method::POST, true, false, true),
            (Method::POST, true, true, true),
            (Method::GET, true, false, false),
            (Method::POST, false, false, false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).await.unwrap();
                    request.push(byte[0]);
                }
                if partial_body {
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{",
                        )
                        .await
                        .unwrap();
                }
                // Closing after receiving the request models a lost vendor acknowledgement.
            });
            let gateway = Gateway::new(ProviderConfig::default()).unwrap();
            let exchange = async {
                let response = gateway
                    .send_logged(
                        gateway.inner.client.request(method.clone(), url),
                        Some(Platform::Ios),
                        "store_api",
                    )
                    .await?;
                mutation_json(response, method != Method::GET).await
            };
            let error = if image_execution {
                IMAGE_EXECUTION.scope((), exchange).await.unwrap_err()
            } else {
                exchange.await.unwrap_err()
            };
            assert_eq!(error.code, "store_upstream_error");
            assert_eq!(error.outcome_unknown, expected_unknown);
            server.await.unwrap();
        }
    }
}
