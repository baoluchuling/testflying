use crate::logs::{self, Event, LogStore};
use crate::registry::{Connector, Registry};
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use store_protocol::logs::{LogRequest, NodeRequest};
use store_protocol::{crypto, StoreError, StoreReply, StoreRequest};
use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

type Result<T> = std::result::Result<T, StoreError>;
struct PendingRequest {
    sender: oneshot::Sender<Result<StoreReply>>,
    firebase: bool,
}
type Pending = Arc<Mutex<HashMap<String, PendingRequest>>>;

#[derive(serde::Serialize)]
#[serde(untagged)]
enum Outbound {
    Existing(NodeRequest),
    StoreReport(Box<store_provider::reports::Request>),
    UpgradeLog(store_provider::upgrade_logs::UpgradeLogRequest),
    AppleReport {
        #[serde(rename = "requestId")]
        request_id: String,
        #[serde(rename = "reportConfig")]
        action: serde_json::Value,
    },
}

impl Outbound {
    fn request_id(&self) -> &str {
        match self {
            Self::Existing(request) => request.request_id(),
            Self::StoreReport(request) => &request.request_id,
            Self::UpgradeLog(request) => &request.request_id,
            Self::AppleReport { request_id, .. } => request_id,
        }
    }
}

impl From<NodeRequest> for Outbound {
    fn from(request: NodeRequest) -> Self {
        Self::Existing(request)
    }
}

struct Connection {
    generation: Uuid,
    sender: mpsc::Sender<Outbound>,
    logs_supported: bool,
    store_versions_supported: bool,
    async_store_images_supported: bool,
    catalog_supported: bool,
    firebase_supported: bool,
    apple_report_config_supported: bool,
    shop_credential_supported: bool,
    apple_report_open_supported: bool,
    store_reports_supported: bool,
    store_report_refresh_supported: bool,
    apple_report_instances_supported: bool,
    google_clicks_report_supported: bool,
    google_stats_supported: bool,
    store_content_supported: bool,
    upgrade_logs_supported: bool,
    close: watch::Sender<bool>,
    screenshot_wake: watch::Sender<()>,
    store_upgrade: watch::Sender<Option<store_update::SignedCommand>>,
    upgrade_capability: Option<crate::store_upgrades::UpgradeCapability>,
    upgrade_kind: crate::ConnectorKind,
    pending: Pending,
}

pub struct Transport {
    logs: Option<Arc<LogStore>>,
    client: reqwest::Client,
    connections: Mutex<HashMap<String, Connection>>,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    timeout: Duration,
}

pub(crate) struct RegistrationContext<'a> {
    pub firebase_supported: bool,
    pub apple_report_config_supported: bool,
    pub shop_credential_supported: bool,
    pub apple_report_open_supported: bool,
    pub store_reports_supported: bool,
    pub store_report_refresh_supported: bool,
    pub apple_report_instances_supported: bool,
    pub google_clicks_report_supported: bool,
    pub google_stats_supported: bool,
    pub store_content_supported: bool,
    pub upgrade_logs_supported: bool,
    pub screenshot_registry: Option<&'a Registry>,
    pub catalog_registry: Option<(&'a Registry, &'a str)>,
    pub upgrade_state: Option<&'a crate::ApiState>,
}

fn disconnected() -> StoreError {
    StoreError::new(
        503,
        "connector_disconnected",
        "Connector disconnected; trigger a new request when available",
    )
}

fn firebase_upgrade_required() -> StoreError {
    StoreError::new(
        409,
        "firebase_upgrade_required",
        "Upgrade this Store Connector for Firebase discovery",
    )
}
fn invalid_firebase_reply() -> StoreError {
    StoreError::new(
        502,
        "firebase_invalid_response",
        "Invalid Firebase discovery response",
    )
}
fn validate_firebase_reply(
    request: &store_protocol::firebase::FirebaseRequest,
    mut reply: StoreReply,
) -> Result<StoreReply> {
    use store_protocol::firebase;
    if reply.request_id != request.request_id
        || !(200..=599).contains(&reply.status)
        || serde_json::to_vec(&reply)
            .map_err(|_| invalid_firebase_reply())?
            .len()
            > store_protocol::crypto::MAX_JSON_BYTES
    {
        return Err(invalid_firebase_reply());
    }
    if reply.status == 200 {
        firebase::validate_response(&request.firebase_action, &reply.body)?;
    } else {
        if reply.status < 400 {
            return Err(invalid_firebase_reply());
        }
        let error = firebase::public_error(reply.body["error"]["code"].as_str().unwrap_or(""));
        reply.status = error.status;
        reply.body = error.body();
    }
    Ok(reply)
}

impl Transport {
    pub fn new(timeout: Duration) -> Result<Self> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(timeout)
            .build()
            .map_err(|_| {
                StoreError::new(500, "http_client", "Cannot initialize Connector transport")
            })?;
        Ok(Self {
            logs: None,
            client,
            connections: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
            timeout,
        })
    }

    pub(crate) fn with_logs(timeout: Duration, logs: Arc<LogStore>) -> Result<Self> {
        let mut transport = Self::new(timeout)?;
        transport.logs = Some(logs);
        Ok(transport)
    }

    fn connection_event(&self, id: &str, name: &'static str, reason: &'static str) {
        if let Some(logs) = &self.logs {
            logs.record(Event {
                name,
                connector_id: Some(id.to_owned()),
                details: serde_json::json!({"reason":reason}),
                ..Default::default()
            });
        }
    }

    pub fn connected(&self, id: &str) -> bool {
        self.connections.lock().unwrap().contains_key(id)
    }
    pub(crate) fn node_upgrade_capability(
        &self,
        id: &str,
        kind: crate::ConnectorKind,
    ) -> Option<crate::store_upgrades::UpgradeCapability> {
        self.connections
            .lock()
            .unwrap()
            .get(id)
            .filter(|c| c.upgrade_kind == kind)
            .and_then(|c| c.upgrade_capability.clone())
    }
    pub fn pending_count(&self, id: &str) -> usize {
        self.connections
            .lock()
            .unwrap()
            .get(id)
            .map(|c| c.pending.lock().unwrap().len())
            .unwrap_or(usize::MAX)
    }
    pub(crate) fn send_node_upgrade(
        &self,
        id: &str,
        command: store_update::SignedCommand,
        kind: crate::ConnectorKind,
    ) {
        if let Some(connection) = self.connections.lock().unwrap().get(id) {
            if connection.upgrade_kind == kind
                && connection
                    .upgrade_capability
                    .as_ref()
                    .is_some_and(|c| c.valid() && c.installed && c.target == command.request.target)
            {
                connection.store_upgrade.send_if_modified(|previous| {
                    if previous.as_ref() == Some(&command) {
                        false
                    } else {
                        *previous = Some(command);
                        true
                    }
                });
            }
        }
    }
    #[cfg(test)]
    pub(crate) fn fixture_upgrade_connection(
        &self,
        id: &str,
        capability: Option<crate::store_upgrades::UpgradeCapability>,
    ) -> watch::Receiver<Option<store_update::SignedCommand>> {
        self.fixture_upgrade_connection_kind(id, capability, crate::ConnectorKind::Store)
    }
    #[cfg(test)]
    pub(crate) fn fixture_upgrade_connection_kind(
        &self,
        id: &str,
        capability: Option<crate::store_upgrades::UpgradeCapability>,
        kind: crate::ConnectorKind,
    ) -> watch::Receiver<Option<store_update::SignedCommand>> {
        let (store_upgrade, receiver) = watch::channel(None);
        self.connections.lock().unwrap().insert(
            id.into(),
            Connection {
                generation: Uuid::new_v4(),
                sender: mpsc::channel(1).0,
                logs_supported: false,
                store_versions_supported: false,
                async_store_images_supported: false,
                catalog_supported: false,
                firebase_supported: false,
                apple_report_config_supported: false,
                shop_credential_supported: false,
                apple_report_open_supported: false,
                store_reports_supported: false,
                store_report_refresh_supported: false,
                apple_report_instances_supported: false,
                google_clicks_report_supported: false,
                google_stats_supported: false,
                store_content_supported: false,
                upgrade_logs_supported: false,
                close: watch::channel(false).0,
                screenshot_wake: watch::channel(()).0,
                store_upgrade,
                upgrade_capability: capability,
                upgrade_kind: kind,
                pending: Arc::default(),
            },
        );
        receiver
    }
    pub fn logs_supported(&self, id: &str) -> bool {
        self.connections
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|c| c.logs_supported)
    }

    pub fn refresh_catalog(&self, id: &str) -> Result<String> {
        let connections = self.connections.lock().unwrap();
        let connection = connections.get(id).ok_or_else(|| {
            StoreError::new(503, "catalog_offline", "Account Store Connector is offline")
        })?;
        if !connection.catalog_supported {
            return Err(StoreError::new(
                409,
                "catalog_upgrade_required",
                "Upgrade this Store Connector for account catalogs",
            ));
        }
        let request_id = Uuid::new_v4().to_string();
        connection
            .sender
            .try_send(
                NodeRequest::Catalog(store_protocol::catalog::CatalogRequest {
                    request_id: request_id.clone(),
                    catalog_action: "refresh".into(),
                })
                .into(),
            )
            .map_err(|_| {
                StoreError::new(
                    409,
                    "catalog_refresh_busy",
                    "Connector command queue is busy; retry refresh",
                )
            })?;
        Ok(request_id)
    }

    pub async fn supports_async_store_images(&self, node: &Connector, token: &str) -> Result<bool> {
        if let Some(supported) = self
            .connections
            .lock()
            .unwrap()
            .get(&node.connector_id)
            .map(|c| c.async_store_images_supported)
        {
            return Ok(supported);
        }
        let base = node.base_url.as_deref().ok_or_else(disconnected)?;
        let mut response = self
            .client
            .get(format!("{base}/health"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| disconnected())?;
        if !response.status().is_success() {
            return Err(StoreError::new(
                502,
                "connector_rejected",
                "Cannot read Connector capabilities",
            ));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| disconnected())? {
            if bytes.len() + chunk.len() > 16 * 1024 {
                return Err(StoreError::new(
                    502,
                    "invalid_connector_reply",
                    "Connector health response exceeded limit",
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        let health: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
            StoreError::new(
                502,
                "invalid_connector_reply",
                "Invalid Connector health response",
            )
        })?;
        Ok(health["asyncStoreImagesSupported"]
            .as_bool()
            .unwrap_or(false))
    }

    pub async fn dispatch_firebase(
        &self,
        node: &Connector,
        token: &str,
        mut request: store_protocol::firebase::FirebaseRequest,
    ) -> Result<StoreReply> {
        request.validate()?;
        // Reserve a non-UUID namespace so even late or duplicate Firebase replies
        // cannot pass CatalogReport's UUID identity check after pending removal.
        let caller_request_id = std::mem::replace(
            &mut request.request_id,
            format!("firebase:{}", Uuid::new_v4()),
        );
        if node.kind != crate::registry::ConnectorKind::Store {
            return Err(StoreError::new(
                422,
                "invalid_connector_kind",
                "Firebase discovery requires a Store Connector",
            ));
        }
        if !node.enabled {
            return Err(StoreError::new(
                409,
                "connector_disabled",
                "Store Connector is disabled",
            ));
        }
        let supported = self
            .connections
            .lock()
            .unwrap()
            .get(&node.connector_id)
            .map(|c| c.firebase_supported);
        let reply = if let Some(supported) = supported {
            if !supported {
                return Err(firebase_upgrade_required());
            }
            self.websocket_request(&node.connector_id, NodeRequest::Firebase(request.clone()))
                .await?
        } else {
            let base = node.base_url.as_deref().ok_or_else(disconnected)?;
            // Probe authenticated health before sending an unknown command to an old node.
            let mut health = self
                .client
                .get(format!("{base}/health"))
                .bearer_auth(token)
                .send()
                .await
                .map_err(|_| disconnected())?;
            if health.status().as_u16() == 404 {
                return Err(firebase_upgrade_required());
            }
            if !health.status().is_success() {
                return Err(disconnected());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = health.chunk().await.map_err(|_| disconnected())? {
                if bytes.len() + chunk.len() > 16 * 1024 {
                    return Err(invalid_firebase_reply());
                }
                bytes.extend_from_slice(&chunk);
            }
            let health: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|_| invalid_firebase_reply())?;
            if health["firebaseProtocol"].as_u64() != Some(1) {
                return Err(firebase_upgrade_required());
            }
            let mut response = self
                .client
                .post(format!("{base}/v1/diagnostics/firebase"))
                .bearer_auth(token)
                .json(&request)
                .send()
                .await
                .map_err(|_| disconnected())?;
            if response.status().as_u16() == 404 {
                return Err(firebase_upgrade_required());
            }
            if !response.status().is_success() {
                return Err(invalid_firebase_reply());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| disconnected())? {
                if bytes.len() + chunk.len() > store_protocol::crypto::MAX_JSON_BYTES {
                    return Err(invalid_firebase_reply());
                }
                bytes.extend_from_slice(&chunk);
            }
            serde_json::from_slice::<StoreReply>(&bytes).map_err(|_| invalid_firebase_reply())?
        };
        let mut reply = validate_firebase_reply(&request, reply)?;
        reply.request_id = caller_request_id;
        Ok(reply)
    }

    pub(crate) fn upgrade_logs_supported(&self, id: &str) -> bool {
        self.connections
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|connection| connection.upgrade_logs_supported)
    }

    pub(crate) async fn dispatch_upgrade_logs(
        &self,
        node_id: &str,
        request: store_provider::upgrade_logs::UpgradeLogRequest,
    ) -> Result<StoreReply> {
        self.websocket_request(node_id, Outbound::UpgradeLog(request))
            .await
    }

    pub async fn dispatch_logs(
        &self,
        node: &Connector,
        token: &str,
        request: LogRequest,
    ) -> Result<StoreReply> {
        request.validate()?;
        if self.connected(&node.connector_id) {
            if !self.logs_supported(&node.connector_id) {
                return Err(StoreError::new(
                    409,
                    "logs_upgrade_required",
                    "Upgrade this node to enable log retrieval",
                ));
            }
            self.websocket_request(&node.connector_id, NodeRequest::Logs(request))
                .await
        } else {
            let base = node.base_url.as_deref().ok_or_else(disconnected)?;
            let mut response = self
                .client
                .post(format!("{base}/v1/diagnostics/logs"))
                .bearer_auth(token)
                .json(&request)
                .send()
                .await
                .map_err(|_| disconnected())?;
            if response.status().as_u16() == 404 {
                return Err(StoreError::new(
                    409,
                    "logs_upgrade_required",
                    "Upgrade this node to enable log retrieval",
                ));
            }
            if !response.status().is_success() {
                return Err(StoreError::new(
                    502,
                    "connector_rejected",
                    "Node rejected the log request",
                ));
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| disconnected())? {
                if bytes.len() + chunk.len() > 128 * 1024 {
                    return Err(StoreError::new(
                        502,
                        "invalid_connector_reply",
                        "Node log reply exceeded limit",
                    ));
                }
                bytes.extend_from_slice(&chunk);
            }
            let reply: StoreReply = serde_json::from_slice(&bytes).map_err(|_| {
                StoreError::new(502, "invalid_connector_reply", "Invalid node log reply")
            })?;
            if reply.request_id != request.request_id || !(200..=599).contains(&reply.status) {
                return Err(StoreError::new(
                    502,
                    "invalid_connector_reply",
                    "Invalid node log reply",
                ));
            }
            Ok(reply)
        }
    }

    pub fn disconnect(&self, id: &str) {
        if let Some(connection) = self.connections.lock().unwrap().remove(id) {
            self.connection_event(id, "connector.disconnected", "center_closed");
            let _ = connection.close.send(true);
            for (_, sender) in connection.pending.lock().unwrap().drain() {
                let _ = sender.sender.send(Err(disconnected()));
            }
        }
    }

    pub(crate) fn notify_screenshot(&self, id: &str) {
        if let Some(connection) = self.connections.lock().unwrap().get(id) {
            connection.screenshot_wake.send_replace(());
        }
    }

    pub fn close_all(&self) {
        let ids: Vec<_> = self.connections.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.disconnect(&id);
        }
    }

    pub async fn dispatch(
        &self,
        node: &Connector,
        token: &str,
        request: StoreRequest,
    ) -> Result<StoreReply> {
        let websocket = self.connected(&node.connector_id);
        self.dispatch_via(node, token, request, websocket).await
    }

    pub async fn dispatch_via(
        &self,
        node: &Connector,
        token: &str,
        request: StoreRequest,
        websocket: bool,
    ) -> Result<StoreReply> {
        let event = Event {
            name: "connector.dispatch",
            request_id: Some(request.request_id.clone()),
            connector_id: Some(node.connector_id.clone()),
            platform: Some(request.platform),
            identifier: Some(request.bundle_identifier.clone()),
            details: serde_json::json!({"operation":request.operation,"transport":if websocket {"wss"} else {"http"}}),
            ..Default::default()
        };
        if let Some(logs) = &self.logs {
            logs.record(event.clone());
        }
        let mut guard = DispatchGuard {
            logs: self.logs.clone(),
            event,
            start: std::time::Instant::now(),
            completed: false,
        };
        let result = self.dispatch_inner(node, token, request, websocket).await;
        guard.event.name = "connector.result";
        let (status, error) = match &result {
            Ok(reply) => (
                reply.status,
                (reply.status >= 400).then(|| {
                    logs::error_summary(
                        reply.body["error"]["code"]
                            .as_str()
                            .unwrap_or("request_failed"),
                        reply.body["error"]["message"].as_str().unwrap_or(""),
                    )
                }),
            ),
            Err(error) => (
                error.status,
                Some(logs::error_summary(&error.code, &error.message)),
            ),
        };
        guard.event.status = Some(status);
        guard.event.details["durationMs"] =
            serde_json::json!(guard.start.elapsed().as_millis() as u64);
        if let Some(error) = error {
            guard.event.details["error"] = serde_json::json!(error);
        }
        if let Ok(reply) = &result {
            guard.event.details["response"] = logs::reply_summary(&reply.body);
        }
        guard.event.details["outcomeUnknown"] = serde_json::json!(status >= 400 && status != 409);
        if let Some(logs) = &guard.logs {
            logs.record(guard.event.clone());
        }
        guard.completed = true;
        result
    }

    async fn dispatch_inner(
        &self,
        node: &Connector,
        token: &str,
        request: StoreRequest,
        websocket: bool,
    ) -> Result<StoreReply> {
        if websocket
            && matches!(
                request.operation,
                store_protocol::Operation::CreateStoreRelease
                    | store_protocol::Operation::StoreReleases
            )
            && request.platform == store_protocol::Platform::Ios
            && !self
                .connections
                .lock()
                .unwrap()
                .get(&node.connector_id)
                .is_some_and(|c| c.store_versions_supported)
        {
            return Err(StoreError::new(
                409,
                "connector_upgrade_required",
                "Upgrade this node to query or create iOS versions",
            ));
        }
        let lock = self
            .locks
            .lock()
            .unwrap()
            .entry(node.connector_id.clone())
            .or_default()
            .clone();
        let _guard = if request.operation.is_upload()
            || matches!(
                request.operation,
                store_protocol::Operation::StartStoreImageSync
                    | store_protocol::Operation::StoreImageSyncStatus
            ) {
            None
        } else {
            Some(lock.try_lock().map_err(|_| {
                StoreError::new(
                    409,
                    "connector_busy",
                    "Another request is executing for this account",
                )
            })?)
        };
        if !websocket {
            let url = format!(
                "{}/v1/execute",
                node.base_url.as_deref().ok_or_else(disconnected)?
            );
            let response = self
                .client
                .post(url)
                .bearer_auth(token)
                .json(&request)
                .send()
                .await
                .map_err(|e| {
                    if e.is_timeout() {
                        StoreError::new(
                            504,
                            "connector_timeout",
                            "Connector timed out; the store outcome may be unknown",
                        )
                    } else {
                        disconnected()
                    }
                })?;
            let status = response.status();
            if !status.is_success() {
                if let Some(logs) = &self.logs {
                    logs.record(Event {
                        name: "connector.http_rejected",
                        request_id: Some(request.request_id.clone()),
                        connector_id: Some(node.connector_id.clone()),
                        status: Some(status.as_u16()),
                        details: serde_json::json!({"transport":"http"}),
                        ..Default::default()
                    });
                }
                return Err(StoreError::new(
                    if status.as_u16() == 409 { 409 } else { 502 },
                    "connector_rejected",
                    "Connector rejected the request",
                ));
            }
            let reply: StoreReply = response.json().await.map_err(|_| {
                StoreError::new(502, "invalid_connector_reply", "Invalid Connector response")
            })?;
            if reply.request_id != request.request_id || !(200..=599).contains(&reply.status) {
                return Err(StoreError::new(
                    502,
                    "invalid_connector_reply",
                    "Connector response did not match the request",
                ));
            }
            Ok(reply)
        } else {
            self.websocket_request(&node.connector_id, NodeRequest::Store(request))
                .await
        }
    }

    pub(crate) fn apple_report_config_supported(&self, node_id: &str) -> bool {
        self.connections
            .lock()
            .unwrap()
            .get(node_id)
            .is_some_and(|connection| connection.apple_report_config_supported)
    }

    pub(crate) fn apple_report_open_supported(&self, node_id: &str) -> bool {
        self.connections
            .lock()
            .unwrap()
            .get(node_id)
            .is_some_and(|connection| connection.apple_report_open_supported)
    }

    pub(crate) fn shop_credential_supported(&self, node_id: &str) -> bool {
        self.connections
            .lock()
            .unwrap()
            .get(node_id)
            .is_some_and(|connection| connection.shop_credential_supported)
    }

    pub(crate) async fn apple_report_config(
        &self,
        node_id: &str,
        action: serde_json::Value,
    ) -> Result<StoreReply> {
        self.websocket_request(
            node_id,
            Outbound::AppleReport {
                request_id: format!("apple-report:{}", Uuid::new_v4()),
                action,
            },
        )
        .await
    }

    pub(crate) async fn store_report(
        &self,
        node_id: &str,
        command: store_provider::reports::Command,
    ) -> Result<StoreReply> {
        self.websocket_request(
            node_id,
            Outbound::StoreReport(Box::new(store_provider::reports::Request {
                request_id: format!("store-report:{}", Uuid::new_v4()),
                store_report: command,
            })),
        )
        .await
    }

    async fn websocket_request(
        &self,
        node_id: &str,
        request: impl Into<Outbound>,
    ) -> Result<StoreReply> {
        let mut request = request.into();
        let report = matches!(&request, Outbound::StoreReport(_));
        let timeout = if report {
            Duration::from_secs(115)
        } else {
            self.timeout
        };
        let (sender, receiver) = oneshot::channel();
        let id = request.request_id().to_owned();
        let pending = {
            let connections = self.connections.lock().unwrap();
            let connection = connections.get(node_id).ok_or_else(disconnected)?;
            if report && !connection.store_reports_supported {
                return Err(StoreError::new(
                    409,
                    "store_report_upgrade_required",
                    "Upgrade the Store Connector to download reports",
                ));
            }
            if matches!(&request, Outbound::StoreReport(report)
                if report.store_report.action.requires_apple_instances())
                && !connection.apple_report_instances_supported
            {
                return Err(StoreError::new(
                    409,
                    "store_report_instances_upgrade_required",
                    "Upgrade the Store Connector to list or select Apple report instances",
                ));
            }
            if matches!(&request, Outbound::StoreReport(report)
                if matches!(report.store_report.action, store_provider::reports::Action::GoogleStats))
                && !connection.google_stats_supported
            {
                return Err(StoreError::new(
                    409,
                    "google_stats_upgrade_required",
                    "Upgrade the Store Connector to list Google Play report objects",
                ));
            }
            if let (false, Outbound::StoreReport(report)) =
                (connection.google_clicks_report_supported, &mut request)
            {
                if report.store_report.action.requires_google_clicks() {
                    return Err(StoreError::new(
                        409,
                        "store_report_clicks_upgrade_required",
                        "Upgrade the Store Connector to download Google clicks by language",
                    ));
                }
                if let Some(source) = &mut report.store_report.scope.play_source {
                    source.clicks_object = None;
                }
            }
            if matches!(&request, Outbound::StoreReport(report)
                if matches!(&report.store_report.action, store_provider::reports::Action::Refresh { .. }))
                && !connection.store_report_refresh_supported
            {
                return Err(StoreError::new(
                    409,
                    "store_report_refresh_upgrade_required",
                    "Upgrade the Store Connector before refreshing reports",
                ));
            }
            if matches!(&request, Outbound::UpgradeLog(_)) && !connection.upgrade_logs_supported {
                return Err(StoreError::new(
                    409,
                    "upgrade_logs_upgrade_required",
                    "Upgrade manager logs require an updated Windows Store Connector",
                ));
            }
            // A capability snapshot taken by the caller may belong to a replaced connection.
            // Check the actual recipient under the same lock as enqueueing the command.
            if matches!(&request, Outbound::Existing(NodeRequest::Firebase(_)))
                && !connection.firebase_supported
            {
                return Err(firebase_upgrade_required());
            }
            if matches!(&request, Outbound::Existing(NodeRequest::Store(request))
                if request.operation.requires_store_content_protocol())
                && !connection.store_content_supported
            {
                return Err(StoreError::new(
                    409,
                    "connector_upgrade_required",
                    "Upgrade this node to use store content lists and review replies",
                ));
            }
            let shop = matches!(&request, Outbound::AppleReport { action, .. }
                if action["type"].as_str().is_some_and(|action| action.starts_with("shop_")));
            if shop && !connection.shop_credential_supported {
                return Err(StoreError::new(
                    409,
                    "shop_credential_upgrade_required",
                    "Upgrade the Store Connector before configuring shop credentials",
                ));
            }
            if !shop
                && matches!(&request, Outbound::AppleReport { .. })
                && !connection.apple_report_config_supported
            {
                return Err(StoreError::new(
                    409,
                    "apple_report_upgrade_required",
                    "Upgrade the Store Connector before configuring Apple reports",
                ));
            }
            if matches!(&request, Outbound::AppleReport { action, .. } if action["type"] == "open")
                && !connection.apple_report_open_supported
            {
                return Err(StoreError::new(
                    409,
                    "apple_report_open_upgrade_required",
                    "Upgrade the Store Connector before opening Apple reports",
                ));
            }
            let pending = connection.pending.clone();
            pending.lock().unwrap().insert(
                id.clone(),
                PendingRequest {
                    sender,
                    firebase: matches!(&request, Outbound::Existing(NodeRequest::Firebase(_))),
                },
            );
            if connection.sender.try_send(request).is_err() {
                pending.lock().unwrap().remove(&id);
                return Err(disconnected());
            }
            pending
        };
        let _pending_guard = PendingGuard { pending, id };
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(disconnected()),
            Err(_) => Err(StoreError::new(
                504,
                "connector_timeout",
                "Connector timed out; the store outcome may be unknown",
            )),
        }
    }

    pub(crate) async fn serve(
        self: Arc<Self>,
        id: String,
        mut socket: WebSocket,
        key: String,
        context: RegistrationContext<'_>,
        register: impl FnOnce(Option<String>, Option<String>) -> Result<()> + Send,
    ) {
        let RegistrationContext {
            firebase_supported,
            apple_report_config_supported,
            shop_credential_supported,
            apple_report_open_supported,
            store_reports_supported,
            store_report_refresh_supported,
            apple_report_instances_supported,
            google_clicks_report_supported,
            google_stats_supported,
            store_content_supported,
            upgrade_logs_supported,
            screenshot_registry,
            catalog_registry,
            upgrade_state,
        } = context;
        let upgrade_kind = if screenshot_registry.is_some() {
            crate::ConnectorKind::Screenshot
        } else {
            crate::ConnectorKind::Store
        };
        let authenticated = tokio::time::timeout(Duration::from_secs(10), async {
            let mut handshake = crypto::handshake(&key, &id, false)?;
            let Some(Ok(Message::Binary(first))) = socket.next().await else {
                return Err(crypto::error());
            };
            if first.len() > crypto::HANDSHAKE_BYTES {
                return Err(crypto::error());
            }
            let mut plain = vec![0; crypto::HANDSHAKE_BYTES];
            let size = handshake
                .read_message(&first, &mut plain)
                .map_err(|_| crypto::error())?;
            // Keep the shared (including screenshot) wire contract unchanged. Store-only
            // extension is authenticated by this Noise handshake and parsed separately.
            let mut value: serde_json::Value =
                serde_json::from_slice(&plain[..size]).map_err(|_| crypto::error())?;
            let upgrade_capability = value
                .as_object_mut()
                .and_then(|v| {
                    v.remove(if upgrade_kind == crate::ConnectorKind::Store {
                        "storeUpgrade"
                    } else {
                        "screenshotUpgrade"
                    })
                })
                .and_then(|v| {
                    serde_json::from_value::<crate::store_upgrades::UpgradeCapability>(v).ok()
                })
                .filter(|c| {
                    upgrade_state.is_some()
                        && c.valid()
                        && (upgrade_kind == crate::ConnectorKind::Store
                            || c.target == "darwin-arm64")
                });
            let registration: crypto::Registration =
                serde_json::from_value(value).map_err(|_| crypto::error())?;
            if registration.connector_id != id {
                return Err(crypto::error());
            }
            let endpoint = registration
                .base_url
                .as_deref()
                .map(store_protocol::upload::normalize_base_url)
                .transpose()?;
            let size = handshake
                .write_message(&[], &mut plain)
                .map_err(|_| crypto::error())?;
            if !bounded_send(&mut socket, Message::Binary(plain[..size].to_vec().into())).await {
                return Err(crypto::error());
            }
            let mut channel = crypto::Channel::new(handshake)?;
            let Some(Ok(Message::Binary(confirm))) = socket.next().await else {
                return Err(crypto::error());
            };
            if channel.decrypt(&confirm)?.as_deref() != Some(b"confirm") {
                return Err(crypto::error());
            }
            Ok((
                channel,
                endpoint,
                registration.connector_version,
                registration.logs_version == Some(1),
                registration.store_versions_version == Some(1),
                registration.async_store_images_supported,
                registration.app_catalog_version == Some(1),
                upgrade_capability,
            ))
        })
        .await;
        let Ok(Ok((
            mut channel,
            endpoint,
            connector_version,
            logs_supported,
            store_versions_supported,
            async_store_images_supported,
            catalog_supported,
            upgrade_capability,
        ))) = authenticated
        else {
            self.connection_event(
                &id,
                "connector.handshake_failed",
                "handshake_rejected_or_timed_out",
            );
            return;
        };
        let (sender, mut requests) = mpsc::channel(1);
        let (close, mut closed) = watch::channel(false);
        let (screenshot_wake, mut screenshot_ready) = watch::channel(());
        let (store_upgrade, mut upgrade_ready) = watch::channel(None);
        let pending: Pending = Arc::default();
        let generation = Uuid::new_v4();
        {
            let mut connections = self.connections.lock().unwrap();
            if connections.contains_key(&id) {
                self.connection_event(&id, "connector.handshake_failed", "duplicate_connection");
                return;
            }
            if register(endpoint, connector_version).is_err() {
                self.connection_event(&id, "connector.handshake_failed", "registration_rejected");
                return;
            }
            connections.insert(
                id.clone(),
                Connection {
                    generation,
                    sender,
                    close,
                    screenshot_wake,
                    store_upgrade,
                    upgrade_capability,
                    upgrade_kind,
                    pending: pending.clone(),
                    logs_supported,
                    store_versions_supported,
                    async_store_images_supported,
                    catalog_supported,
                    firebase_supported,
                    apple_report_config_supported,
                    shop_credential_supported,
                    apple_report_open_supported,
                    store_reports_supported,
                    store_report_refresh_supported,
                    apple_report_instances_supported,
                    google_clicks_report_supported,
                    google_stats_supported,
                    store_content_supported,
                    upgrade_logs_supported,
                },
            );
        }
        self.connection_event(&id, "connector.connected", "encrypted_handshake_complete");
        if let Some(state) = upgrade_state {
            if let Ok(Some(command)) = state.registry.pending_upgrade(&id) {
                self.send_node_upgrade(&id, command, upgrade_kind);
            }
        }
        let Ok(ready) = channel.encrypt(b"ready") else {
            self.disconnect(&id);
            return;
        };
        for record in ready {
            if !bounded_send(&mut socket, Message::Binary(record.into())).await {
                self.disconnect(&id);
                return;
            }
        }
        let (mut write, mut read) = socket.split();
        let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
        let mut last_seen = tokio::time::Instant::now();
        loop {
            tokio::select! {
                _ = closed.changed() => break,
                changed=upgrade_ready.changed(), if upgrade_state.is_some()=> {
                    if changed.is_err() {break;}
                    let command=upgrade_ready.borrow_and_update().clone();
                    let Some(command)=command else {continue;};
                    // Recheck persistent authorization; completed/expired commands are never resent.
                    if !upgrade_state.is_some_and(|s|s.registry.pending_upgrade(&id).ok().flatten().as_ref()==Some(&command)) {continue;}
                    let envelope=if upgrade_kind==crate::ConnectorKind::Store {serde_json::json!({"storeUpgrade":command})} else {serde_json::json!({"screenshotUpgrade":command})};
                    let Ok(bytes)=serde_json::to_vec(&envelope) else {break;};
                    let Ok(records)=channel.encrypt(&bytes) else {break;};
                    let mut sent=true;
                    for record in records {if !bounded_send(&mut write,Message::Binary(record.into())).await {sent=false;break;}}
                    if !sent {break;}
                }
                _ = heartbeat.tick() => {
                    if last_seen.elapsed() > Duration::from_secs(35) {
                        self.connection_event(&id,"connector.heartbeat_failed","heartbeat_timeout");break;
                    }
                    if !bounded_send(&mut write,Message::Ping(Vec::new().into())).await {
                        self.connection_event(&id,"connector.socket_failed","write_failed_or_timed_out");break;
                    }
                    // Recover queued work after reconnect or expiration of an abandoned lease.
                    if !screenshot_ready.has_changed().unwrap_or(false)
                        && screenshot_registry.is_some_and(|registry| registry.has_claimable_screenshot(&id).unwrap_or(false)) {
                        screenshot_ready.mark_changed();
                    }
                }
                changed = screenshot_ready.changed(), if screenshot_registry.is_some() => {
                    if changed.is_err() {break;}
                    let Ok(records) = channel.encrypt(b"screenshot_job_available") else {break;};
                    let mut sent = true;
                    for record in records {
                        if !bounded_send(&mut write, Message::Binary(record.into())).await {sent=false;break;}
                    }
                    if !sent {break;}
                }
                request = requests.recv() => {
                    let Some(request) = request else {break;};
                    // A canceled HTTP caller must not cause a command to be sent later.
                    if !matches!(&request,Outbound::Existing(NodeRequest::Catalog(_))) && !pending.lock().unwrap().contains_key(request.request_id()) {continue;}
                    let Ok(text) = serde_json::to_string(&request) else {break;};
                    let Ok(records)=channel.encrypt(text.as_bytes()) else {break;};
                    let mut sent=true;
                    for record in records {if !bounded_send(&mut write,Message::Binary(record.into())).await {sent=false;break;}}
                    if !sent {break;}
                }
                message = read.next() => {
                    let Some(Ok(message)) = message else {break;};
                    last_seen = tokio::time::Instant::now();
                    match message {
                        Message::Binary(bytes) => {
                            if screenshot_registry.is_some() {break;}
                            let plain=match channel.decrypt(&bytes) {Ok(Some(plain))=>plain,Ok(None)=>continue,Err(_)=>{
                                self.connection_event(&id,"connector.protocol_failed","decrypt_failed");break;
                            }};
                            let Ok(reply) = serde_json::from_slice::<StoreReply>(&plain) else {
                                self.connection_event(&id,"connector.protocol_failed","invalid_reply_json");break;
                            };
                            if !(200..=599).contains(&reply.status) {
                                self.connection_event(&id,"connector.protocol_failed","invalid_reply_status");break;
                            }
                            // Unsolicited upgrade reports never consume normal pending responses.
                            if let Some(body)=reply.body.get("storeUpgradeStatus") {
                                let report=serde_json::from_value::<crate::store_upgrades::UpgradeStatus>(body.clone()).ok()
                                    .filter(|r|reply.status==200&&r.request_id==reply.request_id&&reply.body.as_object().is_some_and(|v|v.len()==1));
                                let accepted=report.as_ref().is_some_and(|report|upgrade_state.is_some_and(|state|crate::store_upgrades::accept_status(state,&id,report).is_ok()));
                                if !accepted {self.connection_event(&id,"connector.upgrade_rejected","invalid_or_unauthorized_upgrade_status");}
                                continue;
                            }
                            // Firebase replies must reach their shape validator before catalog
                            // ingestion. Preserve legacy catalog/business request-ID isolation.
                            let recipient = {
                                let mut pending = pending.lock().unwrap();
                                if pending.get(&reply.request_id).is_some_and(|entry| entry.firebase) {
                                    pending.remove(&reply.request_id)
                                } else { None }
                            };
                            if let Some(sender) = recipient {
                                let _ = sender.sender.send(Ok(reply));
                                continue;
                            }
                            // Catalogs are unsolicited reports and never consume business pending entries.
                            if let Some(body)=reply.body.get("accountAppCatalog") {
                                let valid=serde_json::from_value::<store_protocol::catalog::CatalogReport>(body.clone()).ok().filter(|report|reply.status==200 && report.report_id==reply.request_id && reply.body.as_object().is_some_and(|v|v.len()==1));
                                let accepted=valid.as_ref().is_some_and(|report|catalog_registry.is_some_and(|(registry,token)|registry.ingest_catalog(&id,token,catalog_supported,report).is_ok()));
                                if !accepted {self.connection_event(&id,"connector.catalog_rejected","invalid_or_unauthorized_catalog");}
                                continue;
                            }
                            if let Some(sender) = pending.lock().unwrap().remove(&reply.request_id) {
                                let _ = sender.sender.send(Ok(reply));
                            }
                        }
                        Message::Text(_)=>break,
                        Message::Ping(bytes) => {if !bounded_send(&mut write,Message::Pong(bytes)).await {break;}},
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            }
        }
        self.connection_event(&id, "connector.disconnected", "connection_ended");
        let mut connections = self.connections.lock().unwrap();
        if connections
            .get(&id)
            .is_some_and(|c| c.generation == generation)
        {
            connections.remove(&id);
        }
        drop(connections);
        for (_, sender) in pending.lock().unwrap().drain() {
            let _ = sender.sender.send(Err(disconnected()));
        }
    }
}

struct DispatchGuard {
    logs: Option<Arc<LogStore>>,
    event: Event,
    start: std::time::Instant,
    completed: bool,
}
impl Drop for DispatchGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.event.name = "connector.cancelled";
            self.event.status = Some(499);
            self.event.details["durationMs"] =
                serde_json::json!(self.start.elapsed().as_millis() as u64);
            self.event.details["outcomeUnknown"] = serde_json::json!(true);
            if let Some(logs) = &self.logs {
                logs.record(self.event.clone());
            }
        }
    }
}

struct PendingGuard {
    pending: Pending,
    id: String,
}
impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.pending.lock().unwrap().remove(&self.id);
    }
}

async fn bounded_send<S>(write: &mut S, message: Message) -> bool
where
    S: futures_util::Sink<Message> + Unpin,
{
    matches!(
        tokio::time::timeout(Duration::from_secs(5), write.send(message)).await,
        Ok(Ok(()))
    )
}

#[cfg(test)]
mod firebase_tests {
    use super::*;
    use serde_json::json;
    use store_protocol::firebase::{FirebaseAction, FirebaseRequest};
    fn request() -> FirebaseRequest {
        FirebaseRequest {
            request_id: "fixture".into(),
            firebase_action: FirebaseAction::Projects,
        }
    }
    #[test]
    fn replies_reject_secrets_mismatch_status_size_and_mask_arbitrary_errors() {
        let req = request();
        let good = StoreReply::from_result(req.request_id.clone(), Ok(json!({"projects":[]})));
        assert!(validate_firebase_reply(&req, good.clone()).is_ok());
        let mut bad = good.clone();
        bad.request_id = "wrong".into();
        assert!(validate_firebase_reply(&req, bad).is_err());
        let mut bad = good.clone();
        bad.status = 600;
        assert!(validate_firebase_reply(&req, bad).is_err());
        let mut bad = good.clone();
        bad.status = 202;
        assert!(validate_firebase_reply(&req, bad).is_err());
        let mut bad = good.clone();
        bad.body["privateKey"] = json!("secret");
        assert!(validate_firebase_reply(&req, bad).is_err());
        let mut bad = good.clone();
        bad.body = json!({"projects":[],"padding":"x".repeat(crypto::MAX_JSON_BYTES)});
        assert!(validate_firebase_reply(&req, bad).is_err());
        for code in ["firebase_permission_denied", "private-upstream-error"] {
            let bad = StoreReply {
                request_id: req.request_id.clone(),
                status: 403,
                body: json!({"error":{"code":code,"message":"private-secret"},"access_token":"private-secret"}),
            };
            let reply = validate_firebase_reply(&req, bad).unwrap();
            assert!(!reply.body.to_string().contains("private-secret"));
            assert_eq!(
                reply.status,
                if code == "firebase_permission_denied" {
                    403
                } else {
                    502
                }
            );
        }
    }
    #[tokio::test]
    async fn wrong_kind_disabled_and_offline_fail_before_dispatch() {
        let registry = Registry::open(":memory:", &"44".repeat(32)).unwrap();
        let mut node = registry
            .create(crate::registry::ConnectorInput {
                name: "fixture".into(),
            })
            .unwrap();
        let transport = Transport::new(Duration::from_secs(1)).unwrap();
        assert_eq!(
            transport
                .dispatch_firebase(&node, "fixture", request())
                .await
                .unwrap_err()
                .status,
            503
        );
        node.enabled = false;
        assert_eq!(
            transport
                .dispatch_firebase(&node, "fixture", request())
                .await
                .unwrap_err()
                .status,
            409
        );
        node.kind = crate::registry::ConnectorKind::Screenshot;
        assert_eq!(
            transport
                .dispatch_firebase(&node, "fixture", request())
                .await
                .unwrap_err()
                .status,
            422
        );
    }
    #[tokio::test]
    async fn replacement_connection_rechecks_capability_atomically_and_remains_usable() {
        let transport = Arc::new(Transport::new(Duration::from_secs(2)).unwrap());
        let insert = |supported| {
            let (sender, receiver) = mpsc::channel(1);
            let (close, _closed) = watch::channel(false);
            let (screenshot_wake, _wake) = watch::channel(());
            let pending: Pending = Arc::default();
            transport.connections.lock().unwrap().insert(
                "fixture".into(),
                Connection {
                    generation: Uuid::new_v4(),
                    sender,
                    logs_supported: true,
                    store_versions_supported: true,
                    async_store_images_supported: true,
                    catalog_supported: true,
                    firebase_supported: supported,
                    apple_report_config_supported: true,
                    shop_credential_supported: false,
                    apple_report_open_supported: false,
                    store_reports_supported: false,
                    store_report_refresh_supported: false,
                    apple_report_instances_supported: false,
                    google_clicks_report_supported: false,
                    google_stats_supported: false,
                    store_content_supported: false,
                    upgrade_logs_supported: false,
                    close,
                    screenshot_wake,
                    store_upgrade: watch::channel(None).0,
                    upgrade_capability: None,
                    upgrade_kind: crate::ConnectorKind::Store,
                    pending: pending.clone(),
                },
            );
            (receiver, pending)
        };
        let (_capable_requests, _) = insert(true);
        assert!(transport.connections.lock().unwrap()["fixture"].firebase_supported);
        // This replacement occurs after a caller took the positive capability snapshot.
        let (mut old_requests, pending) = insert(false);
        assert_eq!(
            transport
                .apple_report_config("fixture", json!({"type":"open","appId":"123"}))
                .await
                .unwrap_err()
                .code,
            "apple_report_open_upgrade_required"
        );
        assert_eq!(
            transport
                .websocket_request("fixture", NodeRequest::Firebase(request()))
                .await
                .unwrap_err()
                .code,
            "firebase_upgrade_required"
        );
        assert!(old_requests.try_recv().is_err());
        assert!(pending.lock().unwrap().is_empty());
        assert!(transport.connected("fixture"));
        let sending = transport.clone();
        let business = tokio::spawn(async move {
            sending
                .websocket_request(
                    "fixture",
                    NodeRequest::Store(StoreRequest {
                        request_id: "business".into(),
                        platform: store_protocol::Platform::Ios,
                        bundle_identifier: "com.example.app".into(),
                        operation: store_protocol::Operation::SupportedLocales,
                        payload: json!({}),
                    }),
                )
                .await
        });
        let command = old_requests.recv().await.unwrap();
        assert!(matches!(command, Outbound::Existing(NodeRequest::Store(_))));
        let sender = pending
            .lock()
            .unwrap()
            .remove(command.request_id())
            .unwrap();
        sender
            .sender
            .send(Ok(StoreReply::from_result(
                command.request_id().to_owned(),
                Ok(json!({"locales":[]})),
            )))
            .unwrap();
        assert_eq!(business.await.unwrap().unwrap().status, 200);
        assert!(transport.connected("fixture"));
    }
}

#[cfg(test)]
mod stalled_writer_tests {
    use super::*;
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };
    struct Stalled;
    impl futures_util::Sink<Message> for Stalled {
        type Error = ();
        fn poll_ready(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<std::result::Result<(), ()>> {
            Poll::Pending
        }
        fn start_send(self: Pin<&mut Self>, _: Message) -> std::result::Result<(), ()> {
            Ok(())
        }
        fn poll_flush(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<std::result::Result<(), ()>> {
            Poll::Pending
        }
        fn poll_close(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<std::result::Result<(), ()>> {
            Poll::Ready(Ok(()))
        }
    }
    #[tokio::test(start_paused = true)]
    async fn stalled_socket_write_has_a_deadline() {
        let result = tokio::time::timeout(
            Duration::from_secs(6),
            bounded_send(&mut Stalled, Message::Ping(Vec::new().into())),
        )
        .await
        .expect("Socket write did not respect its deadline");
        assert!(!result);
    }
}

#[cfg(test)]
mod image_status_tests {
    use super::*;
    use axum::{
        routing::{get, post},
        Json, Router,
    };
    use serde_json::json;
    #[tokio::test]
    async fn image_admission_and_status_bypass_business_lock_and_health_negotiates_http_capability()
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .route(
                "/health",
                get(|| async { Json(json!({"asyncStoreImagesSupported":true})) }),
            )
            .route(
                "/v1/execute",
                post(|Json(request): Json<StoreRequest>| async move {
                    let body =
                        if request.operation == store_protocol::Operation::StartStoreImageSync {
                            json!({"jobId":"job","status":"succeeded","executionStatus":"queued"})
                        } else {
                            json!({"jobId":"job","status":"running"})
                        };
                    Json(StoreReply::from_result(request.request_id, Ok(body)))
                }),
            );
        let (stop, stopped) = oneshot::channel();
        let server = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        let registry = Registry::open(":memory:", &"11".repeat(32)).unwrap();
        let mut node = registry
            .create(crate::registry::ConnectorInput {
                name: "fixture".into(),
            })
            .unwrap();
        node.base_url = Some(url);
        let transport = Transport::new(Duration::from_secs(2)).unwrap();
        assert!(transport
            .supports_async_store_images(&node, "fixture")
            .await
            .unwrap());
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        transport
            .locks
            .lock()
            .unwrap()
            .insert(node.connector_id.clone(), lock.clone());
        let _busy = lock.lock().await;
        let mut request = StoreRequest {
            request_id: "status-fixture".into(),
            platform: store_protocol::Platform::Ios,
            bundle_identifier: "com.example.app".into(),
            operation: store_protocol::Operation::StoreImageSyncStatus,
            payload: json!({"jobId":"job"}),
        };
        assert_eq!(
            transport
                .dispatch(&node, "fixture", request.clone())
                .await
                .unwrap()
                .body["status"],
            "running"
        );
        request.operation = store_protocol::Operation::StartStoreImageSync;
        for _ in 0..2 {
            assert_eq!(
                transport
                    .dispatch(&node, "fixture", request.clone())
                    .await
                    .unwrap()
                    .body["executionStatus"],
                "queued"
            );
        }
        request.operation = store_protocol::Operation::Sync;
        assert_eq!(
            transport
                .dispatch(&node, "fixture", request)
                .await
                .unwrap_err()
                .code,
            "connector_busy"
        );
        let _ = stop.send(());
        server.await.unwrap();
    }
}
