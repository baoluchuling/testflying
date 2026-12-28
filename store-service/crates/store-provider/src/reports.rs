use super::*;
use chrono::NaiveDate;
use serde::de::DeserializeOwned;
use tokio::{fs::File, io::AsyncWriteExt};

pub const MAX_FILE: u64 = 128 * 1024 * 1024;
pub const CACHE_SECONDS: u64 = 6 * 60 * 60;
pub const MAX_APPLE_INSTANCES: u16 = 200;
pub const CHUNK: u32 = store_protocol::crypto::CHUNK_BYTES as u32;
const STORAGE_SCOPE: &str = "https://www.googleapis.com/auth/devstorage.read_only";
const STORAGE_ORIGIN: &str = "https://storage.googleapis.com";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlaySource {
    pub bucket: String,
    pub promotion_object: Option<String>,
    pub custom_listing_object: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clicks_object: Option<String>,
}

impl PlaySource {
    pub fn validate(&self) -> Result<()> {
        let suffix = self.bucket.strip_prefix("pubsite_prod_").unwrap_or("");
        if suffix.is_empty()
            || self.bucket.len() > 63
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(invalid(
                "Use the Cloud Storage bucket name shown in Play Console",
            ));
        }
        for object in [
            &self.promotion_object,
            &self.custom_listing_object,
            &self.clicks_object,
        ]
        .into_iter()
        .flatten()
        {
            if object.len() > 512
                || !object.starts_with("stats/")
                || !object.ends_with(".csv")
                || !object.contains("{packageName}")
                || !object.contains("{yyyyMM}")
                || object
                    .split('/')
                    .any(|s| s.is_empty() || matches!(s, "." | ".."))
                || !object
                    .replace("{packageName}", "")
                    .replace("{yyyyMM}", "")
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
            {
                return Err(invalid(
                    "Report object must be a stats/ CSV path containing {packageName} and {yyyyMM}",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    AppleDiscovery,
    AppleDiscoveryDetailed,
    AppleDownloads,
    AppleDownloadsDetailed,
    GoogleConversionCountry,
    GoogleConversionTrafficSource,
    GoogleClicksByLanguage,
    GoogleCustomListing,
    GooglePromotion,
}

impl Kind {
    pub fn apple_name(self) -> Option<&'static str> {
        match self {
            Self::AppleDiscovery => Some("App Store Discovery and Engagement Standard"),
            Self::AppleDiscoveryDetailed => Some("App Store Discovery and Engagement Detailed"),
            Self::AppleDownloads => Some("App Store Downloads Standard"),
            Self::AppleDownloadsDetailed => Some("App Store Downloads Detailed"),
            _ => None,
        }
    }

    pub const APPLE: [Self; 4] = [
        Self::AppleDiscovery,
        Self::AppleDiscoveryDetailed,
        Self::AppleDownloads,
        Self::AppleDownloadsDetailed,
    ];

    pub fn google_name(self) -> Option<&'static str> {
        match self {
            Self::GoogleConversionCountry => Some("storePerformanceCountry"),
            Self::GoogleConversionTrafficSource => Some("storePerformanceTrafficSource"),
            Self::GoogleClicksByLanguage => Some("storePerformanceClicksByLanguage"),
            Self::GoogleCustomListing => Some("customStoreListing"),
            Self::GooglePromotion => Some("promotionalContent"),
            _ => None,
        }
    }

    pub const GOOGLE: [Self; 5] = [
        Self::GoogleConversionCountry,
        Self::GoogleConversionTrafficSource,
        Self::GoogleClicksByLanguage,
        Self::GooglePromotion,
        Self::GoogleCustomListing,
    ];

    pub fn slug(self) -> &'static str {
        match self {
            Self::AppleDiscovery => "apple-discovery",
            Self::AppleDiscoveryDetailed => "apple-discovery-detailed",
            Self::AppleDownloads => "apple-downloads",
            Self::AppleDownloadsDetailed => "apple-downloads-detailed",
            Self::GoogleConversionCountry => "google-conversion-country",
            Self::GoogleConversionTrafficSource => "google-conversion-traffic-source",
            Self::GoogleClicksByLanguage => "google-clicks-by-language",
            Self::GoogleCustomListing => "google-custom-listing",
            Self::GooglePromotion => "google-promotion",
        }
    }
}

#[derive(
    Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
#[serde(rename_all = "lowercase")]
pub enum Granularity {
    #[default]
    Daily,
    Weekly,
    Monthly,
}

impl Granularity {
    pub fn apple(self) -> &'static str {
        match self {
            Self::Daily => "DAILY",
            Self::Weekly => "WEEKLY",
            Self::Monthly => "MONTHLY",
        }
    }
}

pub fn apple_kind(name: &str) -> Option<Kind> {
    match name {
        "App Downloads Standard" => Some(Kind::AppleDownloads),
        "App Downloads Detailed" => Some(Kind::AppleDownloadsDetailed),
        _ => Kind::APPLE
            .into_iter()
            .find(|kind| kind.apple_name() == Some(name)),
    }
}

fn date_is_valid(date: &str) -> bool {
    date.len() == 10
        && date.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
        && NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok()
}

pub fn apple_cursor_is_valid(cursor: &str) -> bool {
    !cursor.is_empty() && cursor.len() <= 2048 && cursor.bytes().all(|b| b.is_ascii_graphic())
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppleInstancesQuery {
    pub kind: Kind,
    pub processing_dates: Vec<String>,
    pub granularities: Vec<Granularity>,
    pub limit: u16,
    pub cursor: Option<String>,
}

impl AppleInstancesQuery {
    pub fn validate(&mut self) -> Result<()> {
        if self.kind.apple_name().is_none()
            || !(1..=MAX_APPLE_INSTANCES).contains(&self.limit)
            || self.processing_dates.len() > usize::from(MAX_APPLE_INSTANCES)
            || !self.processing_dates.iter().all(|date| date_is_valid(date))
            || self.granularities.len() > 3
            || self
                .cursor
                .as_deref()
                .is_some_and(|v| !apple_cursor_is_valid(v))
        {
            return Err(invalid("Invalid Apple report instance filters"));
        }
        self.processing_dates.sort_unstable();
        self.processing_dates.dedup();
        self.granularities.sort_unstable();
        self.granularities.dedup();
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppleInstance {
    pub id: String,
    pub processing_date: String,
    pub granularity: Granularity,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppleInstancePage {
    pub instances: Vec<AppleInstance>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub kind: Kind,
    pub period: String,
    pub granularity: Option<Granularity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

impl Query {
    pub fn validate(&mut self, platform: Platform) -> Result<()> {
        let ios = platform == Platform::Ios;
        if self.kind.apple_name().is_some() != ios {
            return Err(invalid(
                "Report kind does not support the requested platform",
            ));
        }
        if let Some(language) = &mut self.language {
            let normalized = language.trim().to_lowercase();
            if self.kind != Kind::GoogleClicksByLanguage
                || normalized.is_empty()
                || language.len() > 80
                || normalized.len() > 80
                || language.chars().any(char::is_control)
            {
                return Err(invalid(
                    "Use a language value from the Google clicks report",
                ));
            }
            *language = normalized;
        }
        let date = if ios {
            self.period.clone()
        } else {
            format!("{}-01", self.period)
        };
        if !date_is_valid(&date) {
            return Err(invalid(if ios {
                "Apple period must be YYYY-MM-DD"
            } else {
                "Google period must be YYYY-MM"
            }));
        }
        if ios {
            if self
                .instance_id
                .as_deref()
                .is_some_and(|id| apple_id(id).is_err())
            {
                return Err(invalid("Invalid Apple report instance ID"));
            }
            self.granularity = Some(self.granularity.unwrap_or_default());
        } else if self.granularity.is_some() || self.instance_id.is_some() {
            return Err(invalid("Google reports are monthly; omit granularity"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Scope {
    pub account_id: String,
    pub platform: Platform,
    pub identifier: String,
    pub apple_app_id: Option<String>,
    pub account_fingerprint: Option<String>,
    pub play_source: Option<PlaySource>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub request_id: String,
    pub store_report: Command,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub scope: Scope,
    pub action: Action,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Action {
    GoogleStats,
    List {
        query: Query,
    },
    Refresh {
        query: Query,
    },
    AppleInstances {
        query: AppleInstancesQuery,
    },
    Open {
        file_id: String,
    },
    Read {
        file_id: String,
        offset: u64,
        length: u32,
    },
}

impl Action {
    pub fn requires_google_clicks(&self) -> bool {
        matches!(self, Self::List { query } | Self::Refresh { query }
            if query.kind == Kind::GoogleClicksByLanguage)
    }

    pub fn requires_apple_instances(&self) -> bool {
        match self {
            Self::AppleInstances { .. } => true,
            Self::List { query } | Self::Refresh { query } => query.instance_id.is_some(),
            Self::GoogleStats | Self::Open { .. } | Self::Read { .. } => false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileInfo {
    pub file_id: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub origin: Origin,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "provider", rename_all = "lowercase", deny_unknown_fields)]
pub enum Origin {
    Apple { segment: String, checksum: String },
    Google { name: String, generation: String },
}

#[derive(Clone, Debug)]
pub struct Segment {
    pub origin: Origin,
    pub size: u64,
}

fn report_error(status: u16, code: &str, message: &str) -> StoreError {
    StoreError::new(status, code, message)
}

fn malformed() -> StoreError {
    report_error(
        502,
        "store_report_invalid_response",
        "Invalid response from report provider",
    )
}

fn integrity() -> StoreError {
    report_error(
        502,
        "store_report_integrity_failed",
        "Report contents did not match the listed file",
    )
}

pub fn unavailable() -> StoreError {
    report_error(
        404,
        "store_report_unavailable",
        "Report file expired or is unavailable; list reports again",
    )
}

pub fn local_error() -> StoreError {
    report_error(
        503,
        "store_report_storage_error",
        "Unable to stage report on Store Connector",
    )
}

fn provider_status(status: reqwest::StatusCode) -> StoreError {
    match status.as_u16() {
        401 | 403 => report_error(
            403,
            "store_report_access_denied",
            "Report credentials do not have access to this resource",
        ),
        404 => unavailable(),
        429 => report_error(
            429,
            "store_report_rate_limited",
            "Report provider rate limited the request",
        ),
        _ => report_error(
            502,
            "store_report_upstream_error",
            "Report provider request failed",
        ),
    }
}

async fn send(request: reqwest::RequestBuilder) -> Result<Response> {
    let response = request.send().await.map_err(|_| {
        report_error(
            502,
            "store_report_upstream_error",
            "Report provider connection failed",
        )
    })?;
    if !response.status().is_success() {
        return Err(provider_status(response.status()));
    }
    Ok(response)
}

async fn read_json<T: DeserializeOwned>(response: Response) -> Result<T> {
    let mut response = response;
    let mut raw = Vec::new();
    while let Some(bytes) = response.chunk().await.map_err(|_| malformed())? {
        if raw.len().saturating_add(bytes.len()) > 2 * 1024 * 1024 {
            return Err(malformed());
        }
        raw.extend_from_slice(&bytes);
    }
    serde_json::from_slice(&raw).map_err(|_| malformed())
}

#[derive(Deserialize)]
struct ApplePage {
    data: Vec<AppleItem>,
    links: Option<AppleLinks>,
}

#[derive(Deserialize)]
struct AppleResource {
    data: AppleItem,
}

#[derive(Deserialize)]
struct AppleLinks {
    next: Option<String>,
}

#[derive(Deserialize)]
struct AppleItem {
    id: String,
    attributes: Option<AppleAttributes>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppleAttributes {
    access_type: Option<String>,
    name: Option<String>,
    processing_date: Option<String>,
    granularity: Option<String>,
    url: Option<String>,
    checksum: Option<String>,
    size_in_bytes: Option<u64>,
    stopped_due_to_inactivity: Option<bool>,
}

fn apple_id(id: &str) -> Result<&str> {
    if id.is_empty()
        || id.len() > 160
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        || matches!(id, "." | "..")
    {
        return Err(malformed());
    }
    Ok(id)
}

fn apple_next(url: &Url, next: &str) -> Result<Url> {
    let next = url.join(next).map_err(|_| malformed())?;
    if next.origin() != url.origin()
        || next.path() != url.path()
        || !next.username().is_empty()
        || next.password().is_some()
        || next.fragment().is_some()
    {
        return Err(malformed());
    }
    Ok(next)
}

fn signed_apple_url(value: &str) -> Result<Url> {
    let url = Url::parse(value).map_err(|_| malformed())?;
    let host = url.host_str().ok_or_else(malformed)?;
    let s3 = host.strip_suffix(".amazonaws.com").unwrap_or("");
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !s3
            .split('.')
            .any(|part| part == "s3" || part.starts_with("s3-"))
    {
        return Err(malformed());
    }
    Ok(url)
}

fn segment_values(item: AppleItem) -> Result<(Segment, Option<String>)> {
    apple_id(&item.id)?;
    let attrs = item.attributes.ok_or_else(malformed)?;
    let checksum = attrs
        .checksum
        .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(malformed)?
        .to_ascii_lowercase();
    let size = attrs
        .size_in_bytes
        .filter(|n| *n > 0)
        .ok_or_else(malformed)?;
    if size > MAX_FILE {
        return Err(report_error(
            413,
            "store_report_file_too_large",
            "Report file exceeds 128 MiB",
        ));
    }
    Ok((
        Segment {
            origin: Origin::Apple {
                segment: item.id,
                checksum,
            },
            size,
        },
        attrs.url,
    ))
}

impl Gateway {
    async fn apple_report_page(
        &self,
        token: &str,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Vec<AppleItem>> {
        let mut url = Url::parse(&format!(
            "{}{path}",
            self.inner.config.apple_base_url.trim_end_matches('/')
        ))
        .map_err(|_| malformed())?;
        url.query_pairs_mut()
            .extend_pairs(query.iter().copied())
            .append_pair("limit", "200");
        let first = url.clone();
        let mut seen = std::collections::HashSet::new();
        let mut items = Vec::new();
        for _ in 0..8 {
            if !seen.insert(url.clone()) {
                return Err(malformed());
            }
            self.limit(Platform::Ios).await?;
            let page: ApplePage =
                read_json(send(self.inner.client.get(url).bearer_auth(token)).await?).await?;
            items.extend(page.data);
            match page.links.and_then(|l| l.next) {
                Some(next) => url = apple_next(&first, &next)?,
                None => return Ok(items),
            }
        }
        Err(malformed())
    }

    async fn apple_report_id(
        &self,
        token: &str,
        app_id: &str,
        saved_request_id: Option<&str>,
        kind: Kind,
    ) -> Result<Option<String>> {
        // The public query names are already in use by callers. Apple's download
        // reports omit "Store" in the actual API resource name.
        let name = match kind {
            Kind::AppleDownloads => "App Downloads Standard",
            Kind::AppleDownloadsDetailed => "App Downloads Detailed",
            kind => kind.apple_name().ok_or_else(malformed)?,
        };
        let request_id = match saved_request_id {
            Some(id) if self.saved_apple_report_is_active(token, id).await? => id.to_owned(),
            _ => self
                .apple_report_page(
                    token,
                    &format!("/v1/apps/{}/analyticsReportRequests", apple_id(app_id)?),
                    &[("filter[accessType]", "ONGOING")],
                )
                .await?
                .into_iter()
                .find(|item| {
                    item.attributes
                        .as_ref()
                        .is_some_and(|a| a.stopped_due_to_inactivity != Some(true))
                })
                .map(|request| request.id)
                .ok_or_else(|| {
                    report_error(
                        409,
                        "apple_report_request_required",
                        "An active ONGOING analytics report request is required in App Store Connect",
                    )
                })?,
        };
        let reports = self
            .apple_report_page(
                token,
                &format!(
                    "/v1/analyticsReportRequests/{}/reports",
                    apple_id(&request_id)?
                ),
                &[("filter[name]", name)],
            )
            .await?;
        reports
            .into_iter()
            .find(|r| r.attributes.as_ref().and_then(|a| a.name.as_deref()) == Some(name))
            .map(|report| apple_id(&report.id).map(str::to_owned))
            .transpose()
    }

    pub async fn apple_report_instances(
        &self,
        token: &str,
        app_id: &str,
        saved_request_id: Option<&str>,
        query: &AppleInstancesQuery,
    ) -> Result<AppleInstancePage> {
        let Some(report_id) = self
            .apple_report_id(token, app_id, saved_request_id, query.kind)
            .await?
        else {
            return Ok(AppleInstancePage::default());
        };
        let mut url = Url::parse(&format!(
            "{}/v1/analyticsReports/{report_id}/instances",
            self.inner.config.apple_base_url.trim_end_matches('/')
        ))
        .map_err(|_| malformed())?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("limit", &query.limit.to_string());
            if !query.processing_dates.is_empty() {
                pairs.append_pair("filter[processingDate]", &query.processing_dates.join(","));
            }
            if !query.granularities.is_empty() {
                let values = query
                    .granularities
                    .iter()
                    .map(|g| g.apple())
                    .collect::<Vec<_>>();
                pairs.append_pair("filter[granularity]", &values.join(","));
            }
            if let Some(cursor) = query.cursor.as_deref() {
                pairs.append_pair("cursor", cursor);
            }
        }
        self.limit(Platform::Ios).await?;
        let page: ApplePage =
            read_json(send(self.inner.client.get(url.clone()).bearer_auth(token)).await?).await?;
        if page.data.len() > usize::from(query.limit) {
            return Err(malformed());
        }
        let next_cursor = page
            .links
            .and_then(|links| links.next)
            .map(|next| {
                let next = apple_next(&url, &next)?;
                let mut cursors = next.query_pairs().filter(|(field, _)| field == "cursor");
                let cursor = cursors
                    .next()
                    .map(|(_, value)| value.into_owned())
                    .filter(|value| {
                        apple_cursor_is_valid(value) && Some(value) != query.cursor.as_ref()
                    })
                    .ok_or_else(malformed)?;
                if cursors.next().is_some() {
                    return Err(malformed());
                }
                Ok(cursor)
            })
            .transpose()?;
        let instances = page
            .data
            .into_iter()
            .map(|item| {
                apple_id(&item.id)?;
                let attributes = item.attributes.ok_or_else(malformed)?;
                let processing_date = attributes
                    .processing_date
                    .filter(|date| date_is_valid(date))
                    .ok_or_else(malformed)?;
                let granularity = match attributes.granularity.as_deref() {
                    Some("DAILY") => Granularity::Daily,
                    Some("WEEKLY") => Granularity::Weekly,
                    Some("MONTHLY") => Granularity::Monthly,
                    _ => return Err(malformed()),
                };
                if (!query.processing_dates.is_empty()
                    && !query.processing_dates.contains(&processing_date))
                    || (!query.granularities.is_empty()
                        && !query.granularities.contains(&granularity))
                {
                    return Err(malformed());
                }
                Ok(AppleInstance {
                    id: item.id,
                    processing_date,
                    granularity,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(AppleInstancePage {
            instances,
            next_cursor,
        })
    }

    pub async fn apple_report_files(
        &self,
        token: &str,
        app_id: &str,
        saved_request_id: Option<&str>,
        query: &Query,
    ) -> Result<Vec<Segment>> {
        let granularity = query.granularity.unwrap_or_default().apple();
        let Some(report_id) = self
            .apple_report_id(token, app_id, saved_request_id, query.kind)
            .await?
        else {
            return Ok(Vec::new());
        };
        let instances = self
            .apple_report_page(
                token,
                &format!("/v1/analyticsReports/{report_id}/instances"),
                &[
                    ("filter[granularity]", granularity),
                    ("filter[processingDate]", &query.period),
                ],
            )
            .await?;
        let mut segments = Vec::new();
        let mut ids = std::collections::HashSet::new();
        for instance in instances {
            if query
                .instance_id
                .as_ref()
                .is_some_and(|id| id != &instance.id)
                || !instance.attributes.as_ref().is_some_and(|a| {
                    a.processing_date.as_deref() == Some(&query.period)
                        && a.granularity.as_deref() == Some(granularity)
                })
            {
                continue;
            }
            let files = self
                .apple_report_page(
                    token,
                    &format!(
                        "/v1/analyticsReportInstances/{}/segments",
                        apple_id(&instance.id)?
                    ),
                    &[],
                )
                .await?;
            for file in files {
                if ids.insert(file.id.clone()) {
                    segments.push(segment_values(file)?.0);
                }
                if segments.len() > 200 {
                    return Err(malformed());
                }
            }
        }
        Ok(segments)
    }

    async fn saved_apple_report_is_active(&self, token: &str, id: &str) -> Result<bool> {
        let url = format!(
            "{}/v1/analyticsReportRequests/{}",
            self.inner.config.apple_base_url.trim_end_matches('/'),
            apple_id(id)?
        );
        self.limit(Platform::Ios).await?;
        match send(self.inner.client.get(url).bearer_auth(token)).await {
            Ok(response) => {
                let resource: AppleResource = read_json(response).await?;
                Ok(resource.data.id == id
                    && resource.data.attributes.is_some_and(|attributes| {
                        attributes.access_type.as_deref() == Some("ONGOING")
                            && attributes.stopped_due_to_inactivity == Some(false)
                    }))
            }
            Err(error) if matches!(error.status, 403 | 404) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn send_google_report(
        &self,
        request: reqwest::RequestBuilder,
        step: &'static str,
    ) -> Result<Response> {
        let response = self
            .send_logged(request, Some(Platform::Android), step)
            .await
            .map_err(|_| {
                report_error(
                    502,
                    "store_report_upstream_error",
                    "Report provider connection failed",
                )
            })?;
        if !response.status().is_success() {
            return Err(provider_status(response.status()));
        }
        Ok(response)
    }

    async fn google_storage_token(&self) -> Result<String> {
        let account = self
            .inner
            .google
            .as_ref()
            .ok_or_else(|| credential("Google credentials are not configured"))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| credential("Invalid system clock"))?
            .as_secs();
        let mut cache = self.inner.google_storage_token.lock().await;
        if let Some((token, expires)) = &*cache {
            if now + 60 < *expires {
                return Ok(token.clone());
            }
        }
        let assertion = encode(&Header::new(Algorithm::RS256), &json!({"iss":account.email,
            "scope":STORAGE_SCOPE,"aud":self.inner.config.google_token_url,"iat":now,"exp":now+3600}),
            &account.key).map_err(|_| credential("Cannot sign Google assertion"))?;
        let value: Value = read_json(
            self.send_google_report(
                self.inner
                    .client
                    .post(&self.inner.config.google_token_url)
                    .form(&[
                        ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                        ("assertion", assertion.as_str()),
                    ]),
                "google_report_token",
            )
            .await?,
        )
        .await?;
        let token = s(&value, "access_token");
        if token.is_empty() {
            return Err(malformed());
        }
        let expires = now + value["expires_in"].as_u64().unwrap_or(3600).min(3600);
        *cache = Some((token.to_owned(), expires));
        Ok(token.to_owned())
    }

    /// List metadata only. Keep page tokens and other applications' files on the node.
    pub async fn google_stats(&self, source: &PlaySource, identifier: &str) -> Result<GoogleStats> {
        source.validate()?;
        let token = self.google_storage_token().await?;
        let mut stats = GoogleStats::default();
        self.scan_google_stats(source, identifier, &token, PROMOTION_PREFIX, &mut stats)
            .await?;
        self.scan_google_stats(source, identifier, &token, "stats/", &mut stats)
            .await?;
        Ok(stats)
    }

    async fn scan_google_stats(
        &self,
        source: &PlaySource,
        identifier: &str,
        token: &str,
        prefix: &str,
        stats: &mut GoogleStats,
    ) -> Result<()> {
        let mut cursor: Option<String> = None;
        for _ in 0..32 {
            let mut url = google_objects_url(&source.bucket)?;
            url.query_pairs_mut()
                .append_pair("prefix", prefix)
                .append_pair("fields", "items(name),nextPageToken")
                .append_pair("maxResults", "1000");
            if let Some(page_token) = &cursor {
                url.query_pairs_mut().append_pair("pageToken", page_token);
            }
            self.limit(Platform::Android).await?;
            let response = self
                .send_google_report(
                    self.inner.client.get(url).bearer_auth(token),
                    "google_stats_list",
                )
                .await?;
            let page: StatsPage = read_json(response).await?;
            stats.add_page(identifier, &page, prefix)?;
            if stats.truncated {
                return Ok(());
            }
            match page.next_page_token {
                None => return Ok(()),
                Some(next)
                    if !next.is_empty() && next.len() <= 4096 && cursor.as_ref() != Some(&next) =>
                {
                    cursor = Some(next);
                }
                _ => return Err(malformed()),
            }
        }
        stats.truncated = true;
        Ok(())
    }

    pub async fn google_report_files(
        &self,
        source: &PlaySource,
        identifier: &str,
        query: &Query,
    ) -> Result<Vec<Segment>> {
        source.validate()?;
        let month = query.period.replace('-', "");
        let token = self.google_storage_token().await?;
        let names = match query.kind {
            Kind::GoogleConversionCountry => vec![format!(
                "stats/store_performance/store_performance_{identifier}_{month}_country.csv"
            )],
            Kind::GoogleConversionTrafficSource => vec![format!(
                "stats/store_performance/store_performance_{identifier}_{month}_traffic_source.csv"
            )],
            Kind::GooglePromotion => promotion_names(identifier, &month).to_vec(),
            Kind::GoogleClicksByLanguage | Kind::GoogleCustomListing => {
                self.store_listing_names(source, identifier, &month, query.kind, &token)
                    .await?
            }
            _ => return Err(malformed()),
        };
        let mut files = Vec::new();
        for name in names {
            if let Some(segment) = self.google_report_metadata(source, &name, &token).await? {
                files.push(segment);
            }
        }
        Ok(files)
    }

    async fn store_listing_names(
        &self,
        source: &PlaySource,
        identifier: &str,
        month: &str,
        kind: Kind,
        token: &str,
    ) -> Result<Vec<String>> {
        let template = match kind {
            Kind::GoogleClicksByLanguage => &source.clicks_object,
            Kind::GoogleCustomListing => &source.custom_listing_object,
            _ => return Err(malformed()),
        };
        if let Some(template) = template {
            return Ok(vec![configured_object(template, identifier, month)]);
        }
        if !identifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(malformed());
        }
        let mut names = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..32 {
            let mut url = google_objects_url(&source.bucket)?;
            url.query_pairs_mut()
                .append_pair("prefix", "stats/")
                .append_pair("matchGlob", &format!("stats/**{identifier}*{month}*.csv"))
                .append_pair("fields", "items(name),nextPageToken")
                .append_pair("maxResults", "1000");
            if let Some(page_token) = &cursor {
                url.query_pairs_mut().append_pair("pageToken", page_token);
            }
            self.limit(Platform::Android).await?;
            let response = self
                .send_google_report(
                    self.inner.client.get(url).bearer_auth(token),
                    "google_stats_list",
                )
                .await?;
            let page: StatsPage = read_json(response).await?;
            for item in page.items {
                if matches_listing(&item.name, identifier, month, kind) {
                    names.push(item.name);
                }
            }
            if names.len() > 200 {
                return Err(report_error(
                    413,
                    "store_report_too_many_files",
                    "Too many report files",
                ));
            }
            match page.next_page_token {
                None => return Ok(names),
                Some(next)
                    if !next.is_empty() && next.len() <= 4096 && cursor.as_ref() != Some(&next) =>
                {
                    cursor = Some(next);
                }
                _ => return Err(malformed()),
            }
        }
        Err(report_error(
            413,
            "store_report_too_many_files",
            "Too many report pages",
        ))
    }

    async fn google_report_metadata(
        &self,
        source: &PlaySource,
        name: &str,
        token: &str,
    ) -> Result<Option<Segment>> {
        let mut url = google_object_url(&source.bucket, name)?;
        url.query_pairs_mut()
            .append_pair("fields", "name,size,generation");
        self.limit(Platform::Android).await?;
        let response = match self
            .send_google_report(
                self.inner.client.get(url).bearer_auth(token),
                "google_report_metadata",
            )
            .await
        {
            Ok(response) => response,
            Err(error) if error.status == 404 => return Ok(None),
            Err(error) => return Err(error),
        };
        let item: GoogleObject = read_json(response).await?;
        if item.name != name
            || item.generation.is_empty()
            || item.generation.len() > 20
            || !item.generation.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(malformed());
        }
        let size = item
            .size
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(malformed)?;
        if size > MAX_FILE {
            return Err(report_error(
                413,
                "store_report_file_too_large",
                "Report file exceeds 128 MiB",
            ));
        }
        Ok(Some(Segment {
            origin: Origin::Google {
                name: item.name,
                generation: item.generation,
            },
            size,
        }))
    }

    pub async fn stage_report(
        &self,
        scope: &Scope,
        segment: &Segment,
        apple_token: Option<&str>,
        file: &mut File,
    ) -> Result<()> {
        let (response, expected_md5) = match &segment.origin {
            Origin::Apple {
                segment: id,
                checksum,
            } => {
                self.limit(Platform::Ios).await?;
                let endpoint = format!(
                    "{}/v1/analyticsReportSegments/{}",
                    self.inner.config.apple_base_url.trim_end_matches('/'),
                    apple_id(id)?
                );
                let body: AppleSingle = read_json(
                    send(
                        self.inner
                            .client
                            .get(endpoint)
                            .bearer_auth(apple_token.ok_or_else(malformed)?),
                    )
                    .await?,
                )
                .await?;
                if &body.data.id != id {
                    return Err(integrity());
                }
                let (latest, url) = segment_values(body.data)?;
                if latest.size != segment.size
                    || !matches!(&latest.origin, Origin::Apple { checksum: sum, .. } if sum == checksum)
                {
                    return Err(integrity());
                }
                let url = signed_apple_url(url.as_deref().ok_or_else(malformed)?)?;
                let client = Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .connect_timeout(Duration::from_secs(10))
                    .timeout(Duration::from_secs(90))
                    .build()
                    .map_err(|_| malformed())?;
                (send(client.get(url)).await?, Some(checksum.as_str()))
            }
            Origin::Google { name, generation } => {
                let source = scope.play_source.as_ref().ok_or_else(malformed)?;
                let mut url = google_object_url(&source.bucket, name)?;
                url.query_pairs_mut()
                    .append_pair("alt", "media")
                    .append_pair("generation", generation);
                self.limit(Platform::Android).await?;
                let token = self.google_storage_token().await?;
                (
                    self.send_google_report(
                        self.inner
                            .client
                            .get(url)
                            .bearer_auth(token)
                            .header("accept-encoding", "gzip"),
                        "google_report_download",
                    )
                    .await?,
                    None,
                )
            }
        };
        write_report(response, segment.size, expected_md5, file).await
    }
}

#[derive(Deserialize)]
struct AppleSingle {
    data: AppleItem,
}

#[derive(Deserialize)]
struct GoogleObject {
    name: String,
    size: String,
    generation: String,
}

fn configured_object(template: &str, identifier: &str, month: &str) -> String {
    template
        .replace("{packageName}", identifier)
        .replace("{yyyyMM}", month)
}

fn promotion_names(identifier: &str, month: &str) -> [String; 2] {
    ["overview", "promotional_content_id"].map(|dimension| {
        format!("{PROMOTION_PREFIX}promotional_content_{identifier}_{month}_{dimension}.csv")
    })
}

fn matches_listing(name: &str, identifier: &str, month: &str, kind: Kind) -> bool {
    if !app_csv(name, identifier) || name.starts_with(PROMOTION_PREFIX) {
        return false;
    }
    let Some((prefix, suffix)) = name.split_once(identifier) else {
        return false;
    };
    let Some((before, after)) = suffix.split_once(month) else {
        return false;
    };
    if !before.ends_with(['_', '-', '/']) || !after.starts_with(['_', '-', '.', '/']) {
        return false;
    }
    let descriptor = format!("{prefix}{before}{after}")
        .to_ascii_lowercase()
        .replace('-', "_");
    let custom = descriptor.contains("custom_store_listing")
        || descriptor.contains("custom_listing")
        || descriptor.contains("custom_store_page");
    match kind {
        Kind::GoogleCustomListing => custom,
        Kind::GoogleClicksByLanguage => {
            !custom
                && descriptor.contains("language")
                && (descriptor.contains("click")
                    || descriptor.contains("store_performance")
                    || descriptor.contains("store_listing"))
        }
        _ => false,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatsPage {
    #[serde(default)]
    items: Vec<StatsObject>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct StatsObject {
    name: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoogleStats {
    pub files: Vec<String>,
    pub promotion_candidates: Vec<String>,
    #[serde(default)]
    pub truncated: bool,
}

const PROMOTION_PREFIX: &str = "stats/promotional_content/";

fn app_csv(name: &str, identifier: &str) -> bool {
    name.starts_with("stats/")
        && name.ends_with(".csv")
        && name.len() <= 512
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        && !name.split('/').any(|s| matches!(s, "" | "." | ".."))
        && name.match_indices(identifier).any(|(start, _)| {
            let before = name.as_bytes()[..start].last();
            let after = name.as_bytes().get(start + identifier.len());
            matches!(before, Some(b'/' | b'_' | b'-')) && matches!(after, Some(b'/' | b'_' | b'-'))
        })
}

impl GoogleStats {
    fn add_page(&mut self, identifier: &str, page: &StatsPage, prefix: &str) -> Result<()> {
        for item in &page.items {
            let name = &item.name;
            if !name.starts_with(prefix) {
                return Err(malformed());
            }
            if prefix == "stats/" && name.starts_with(PROMOTION_PREFIX) {
                continue;
            }
            if !app_csv(name, identifier) {
                continue;
            }
            if self.files.len() >= 1000 {
                self.truncated = true;
                break;
            }
            if name.starts_with(PROMOTION_PREFIX) {
                self.promotion_candidates.push(name.clone());
            }
            self.files.push(name.clone());
        }
        Ok(())
    }

    pub fn valid_for(&self, identifier: &str) -> bool {
        self.files.len() <= 1000
            && self.files.iter().all(|name| app_csv(name, identifier))
            && self.promotion_candidates.iter().eq(self
                .files
                .iter()
                .filter(|name| name.starts_with(PROMOTION_PREFIX)))
    }
}

fn google_objects_url(bucket: &str) -> Result<Url> {
    Url::parse(&format!("{STORAGE_ORIGIN}/storage/v1/b/{bucket}/o")).map_err(|_| malformed())
}

fn google_object_url(bucket: &str, name: &str) -> Result<Url> {
    let mut url = google_objects_url(bucket)?;
    url.path_segments_mut().map_err(|_| malformed())?.push(name);
    Ok(url)
}

async fn write_report(
    mut response: Response,
    size: u64,
    expected_md5: Option<&str>,
    file: &mut File,
) -> Result<()> {
    if size == 0 || size > MAX_FILE || response.content_length().is_some_and(|n| n != size) {
        return Err(integrity());
    }
    let mut used = 0u64;
    let mut md5 = md5::Context::new();
    while let Some(bytes) = response.chunk().await.map_err(|_| integrity())? {
        used += bytes.len() as u64;
        if used > size {
            return Err(integrity());
        }
        if expected_md5.is_some() {
            md5.consume(&bytes);
        }
        file.write_all(&bytes).await.map_err(|_| local_error())?;
    }
    if used != size
        || expected_md5.is_some_and(|expected| format!("{:x}", md5.compute()) != expected)
    {
        return Err(integrity());
    }
    file.flush().await.map_err(|_| local_error())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Query as Parameters, routing::get, Json, Router};
    use std::collections::HashMap;

    #[test]
    fn stats_pages_only_return_matching_application_csv_files() {
        let mut stats = GoogleStats::default();
        for page in [
            json!({"items":[{"name":"stats/promotional_content/report_com.example.app2_202611.csv"},
                            {"name":"stats/other/report_com.example.app_202611.csv"}],"nextPageToken":"next"}),
            json!({"items":[{"name":"stats/promotional_content/report_com.example.app_202611.csv"},
                            {"name":"stats/promotional_content/report_com.example.app_202611.zip"}]}),
        ] {
            stats
                .add_page(
                    "com.example.app",
                    &serde_json::from_value(page).unwrap(),
                    "stats/",
                )
                .unwrap();
        }
        assert!(stats.valid_for("com.example.app"));
        assert!(!stats.valid_for("com.example.app2"));
        assert_eq!(stats.files.len(), 1);
        let page = serde_json::from_value(json!({"items":[{"name":"stats/promotional_content/report_com.example.app_202611.csv"}]})).unwrap();
        stats
            .add_page("com.example.app", &page, PROMOTION_PREFIX)
            .unwrap();
        assert_eq!(
            stats.promotion_candidates,
            ["stats/promotional_content/report_com.example.app_202611.csv"]
        );
    }

    #[test]
    fn promotion_files_survive_a_large_stats_directory() {
        let mut stats = GoogleStats::default();
        let name = "stats/promotional_content/report_com.example.app_202611.csv";
        let page = serde_json::from_value(json!({"items":[{"name":name}]})).unwrap();
        stats
            .add_page("com.example.app", &page, PROMOTION_PREFIX)
            .unwrap();
        let page = StatsPage {
            items: (0..1000)
                .map(|i| StatsObject {
                    name: format!("stats/other/report_com.example.app_{i}.csv"),
                })
                .collect(),
            next_page_token: None,
        };
        stats.add_page("com.example.app", &page, "stats/").unwrap();
        assert!(stats.truncated);
        assert_eq!(stats.files.len(), 1000);
        assert_eq!(stats.promotion_candidates, [name]);
        assert!(stats.valid_for("com.example.app"));
    }

    #[tokio::test]
    async fn google_report_failures_log_stage_and_vendor_codes_without_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("connector.json");
        std::fs::write(&config, "{}").unwrap();
        let log = diagnostics::Log::for_config(&config, "test-node").unwrap();
        let gateway =
            Gateway::with_log(ProviderConfig::default(), None, Some(log.clone())).unwrap();
        let mock = Router::new()
            .route(
                "/token",
                axum::routing::post(|| async {
                    (axum::http::StatusCode::UNAUTHORIZED, Json(json!({
                        "error":"invalid_grant","error_description":"private-credential"
                    })))
                }),
            )
            .route(
                "/object",
                get(|| async {
                    (axum::http::StatusCode::FORBIDDEN, Json(json!({
                        "error":{"status":"PERMISSION_DENIED","errors":[{"reason":"accessDenied"}],
                        "message":"private-credential lacks storage.objects.get on private-bucket"}
                    })))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let query = Query {
            kind: Kind::GoogleConversionCountry,
            period: "2026-11".into(),
            granularity: None,
            instance_id: None,
            language: None,
        };
        let id = "12345678-1234-1234-1234-123456789abc";
        let request_id = format!("store-report:{id}");
        let stages = [
            ("google_report_token", 401, Method::POST, "token"),
            ("google_report_metadata", 403, Method::GET, "object"),
            ("google_report_download", 403, Method::GET, "object"),
        ];
        for (step, _, method, path) in &stages {
            let request = gateway
                .inner
                .client
                .request(
                    method.clone(),
                    format!("http://{address}/{path}?key=private-query"),
                )
                .bearer_auth("private-token")
                .body("private-assertion");
            let error = diagnostics::report_scope(
                &request_id,
                "com.example.app",
                "list",
                diagnostics::report_query(&query, gateway.send_google_report(request, step)),
            )
            .await
            .unwrap_err();
            assert_eq!(error.status, 403);
            assert_eq!(error.code, "store_report_access_denied");
        }
        server.abort();
        let snapshot = log.latest_snapshot().unwrap();
        let text =
            std::fs::read_to_string(log.directory().join(snapshot["file"].as_str().unwrap()))
                .unwrap();
        assert!(!text.contains("private-"));
        let errors: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|entry| entry["event"] == "upstream.error")
            .collect();
        assert_eq!(errors.len(), stages.len());
        for (entry, (step, status, _, _)) in errors.iter().zip(stages) {
            assert_eq!(entry["requestId"], id);
            assert_eq!(entry["identifier"], "com.example.app");
            assert_eq!(entry["reportType"], "storePerformanceCountry");
            assert_eq!(entry["month"], "2026-11");
            assert_eq!(entry["details"]["step"], step);
            assert_eq!(entry["details"]["status"], status);
        }
        assert_eq!(errors[0]["details"]["vendor"]["code"], "invalid_grant");
        assert_eq!(errors[1]["details"]["vendor"]["reason"], "accessDenied");
        assert_eq!(
            errors[2]["details"]["vendor"]["permission"],
            "storage.objects.get"
        );
    }

    #[tokio::test]
    async fn queries_apple_download_reports_by_their_upstream_names() {
        let mock = Router::new()
            .route(
                "/v1/analyticsReportRequests/ongoing",
                get(|| async {
                    Json(json!({"data":{"id":"ongoing","attributes":{
                        "accessType":"ONGOING","stoppedDueToInactivity":false
                    }}}))
                }),
            )
            .route(
                "/v1/analyticsReportRequests/ongoing/reports",
                get(
                    |Parameters(params): Parameters<HashMap<String, String>>| async move {
                        let name = params.get("filter[name]").map(String::as_str);
                        let id = match name {
                            Some("App Downloads Standard") => "standard",
                            Some("App Downloads Detailed") => "detailed",
                            _ => return Json(json!({"data":[]})),
                        };
                        Json(json!({"data":[{"id":id,"attributes":{"name":name}}]}))
                    },
                ),
            )
            .route(
                "/v1/analyticsReports/{report}/instances",
                get(
                    |axum::extract::Path(report): axum::extract::Path<String>,
                     Parameters(params): Parameters<HashMap<String, String>>| async move {
                        let mut page = json!({"data":[{"id":report,"attributes":{
                            "processingDate":"2026-12-16","granularity":"DAILY"
                        }}]});
                        if params.get("limit").is_some_and(|limit| limit == "1") {
                            assert_eq!(params["filter[processingDate]"], "2026-12-15,2026-12-16");
                            assert_eq!(params["filter[granularity]"], "DAILY,WEEKLY");
                            if !params.contains_key("cursor") {
                                page["links"] = json!({"next":"?cursor=second%2Bpage"});
                            } else {
                                assert_eq!(params["cursor"], "second+page");
                            }
                        }
                        Json(page)
                    },
                ),
            )
            .route(
                "/v1/analyticsReportInstances/{instance}/segments",
                get(
                    |axum::extract::Path(instance): axum::extract::Path<String>| async move {
                        Json(json!({"data":[{"id":instance,"attributes":{
                            "checksum":"0123456789abcdef0123456789abcdef","sizeInBytes":128
                        }}]}))
                    },
                ),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let gateway = Gateway::new(crate::ProviderConfig {
            apple_base_url: format!("http://{address}"),
            ..Default::default()
        })
        .unwrap();
        let mut instances = AppleInstancesQuery {
            kind: Kind::AppleDownloadsDetailed,
            processing_dates: vec!["2026-12-16".into(), "2026-12-15".into()],
            granularities: vec![Granularity::Weekly, Granularity::Daily],
            limit: 1,
            cursor: None,
        };
        instances.validate().unwrap();
        let page = gateway
            .apple_report_instances("test-token", "123", Some("ongoing"), &instances)
            .await
            .unwrap();
        assert_eq!(page.instances[0].id, "detailed");
        assert_eq!(page.next_cursor.as_deref(), Some("second+page"));
        instances.cursor = page.next_cursor;
        let page = gateway
            .apple_report_instances("test-token", "123", Some("ongoing"), &instances)
            .await
            .unwrap();
        assert!(page.next_cursor.is_none());
        for (kind, public_name, expected_segment) in [
            (
                Kind::AppleDownloads,
                "App Store Downloads Standard",
                "standard",
            ),
            (
                Kind::AppleDownloadsDetailed,
                "App Store Downloads Detailed",
                "detailed",
            ),
        ] {
            assert_eq!(kind.apple_name(), Some(public_name));
            let mut query = Query {
                kind,
                period: "2026-12-16".into(),
                granularity: Some(Granularity::Daily),
                instance_id: None,
                language: None,
            };
            let files = gateway
                .apple_report_files("test-token", "123", Some("ongoing"), &query)
                .await
                .unwrap();
            assert_eq!(files.len(), 1);
            assert!(
                matches!(&files[0].origin, Origin::Apple { segment, .. } if segment == expected_segment)
            );
            query.instance_id = Some("foreign-instance".into());
            assert!(gateway
                .apple_report_files("test-token", "123", Some("ongoing"), &query)
                .await
                .unwrap()
                .is_empty());
        }
        server.abort();
        let _ = server.await;
    }

    #[test]
    fn validates_period_and_platform_without_accepting_ambiguous_dates() {
        let mut query = Query {
            kind: Kind::AppleDownloads,
            period: "2026-02-29".into(),
            granularity: None,
            instance_id: None,
            language: None,
        };
        assert!(query.validate(Platform::Ios).is_err());
        query.period = "2024-02-29".into();
        assert!(query.validate(Platform::Ios).is_ok());
        assert_eq!(query.granularity, Some(Granularity::Daily));
        query.kind = Kind::GooglePromotion;
        query.period = "2024-02".into();
        assert!(query.validate(Platform::Android).is_err());
        query.granularity = None;
        assert!(query.validate(Platform::Android).is_ok());
    }

    #[test]
    fn provider_urls_and_object_names_are_scoped() {
        let first =
            Url::parse("https://api.appstoreconnect.apple.com/v1/apps/123/analyticsReportRequests")
                .unwrap();
        assert!(apple_next(&first, "?cursor=abc").is_ok());
        assert!(apple_next(
            &first,
            "https://elsewhere.test/v1/apps/123/analyticsReportRequests"
        )
        .is_err());
        assert!(apple_next(&first, "/v1/apps/456/analyticsReportRequests?cursor=abc").is_err());
        assert!(
            signed_apple_url("https://bucket.s3.us-east-1.amazonaws.com/object?signature=x")
                .is_ok()
        );
        assert!(signed_apple_url("https://s3.amazonaws.com.other.test/object").is_err());
        let name = configured_object(
            "stats/promo_{packageName}_{yyyyMM}.csv",
            "com.example.app",
            "202611",
        );
        let url = google_object_url("pubsite_prod_123", &name).unwrap();
        assert!(url
            .path()
            .ends_with("/o/stats%2Fpromo_com.example.app_202611.csv"));
    }

    #[test]
    fn monthly_play_objects_are_scoped_to_app_and_report() {
        let app = "com.example.app";
        let month = "202611";
        assert_eq!(promotion_names(app, month), [
            "stats/promotional_content/promotional_content_com.example.app_202611_overview.csv",
            "stats/promotional_content/promotional_content_com.example.app_202611_promotional_content_id.csv",
        ]);
        let clicks = Kind::GoogleClicksByLanguage;
        let custom = Kind::GoogleCustomListing;
        let language =
            "stats/store_performance/store_performance_com.example.app_202611_language.csv";
        let listing = "stats/custom_store_listing/custom_store_listing_com.example.app_202611.csv";
        assert!(matches_listing(language, app, month, clicks));
        assert!(matches_listing(listing, app, month, custom));
        assert!(!matches_listing(listing, app, month, clicks));
        assert!(!matches_listing(language, "com.example", month, clicks));
        assert!(!matches_listing(language, app, "202610", clicks));
        assert!(!matches_listing(
            "stats/store_performance/store_performance_com.example.app_202611_country.csv",
            app,
            month,
            clicks
        ));
    }
}
