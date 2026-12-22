//! Node-local Apple reporting credentials. Only the node decrypts the browser payload.
use crate::{Executor, Platform};
use aes_gcm::{
    aead::{Aead, Payload},
    Aes256Gcm, KeyInit, Nonce,
};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use reqwest::{Client, StatusCode, Url};
use rsa::{pkcs8::EncodePublicKey, Oaep, RsaPrivateKey, RsaPublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use store_protocol::{StoreError, StoreReply};
use tempfile::NamedTempFile;
use uuid::Uuid;

const CREDENTIAL_LIMIT: usize = 4096;
const CHALLENGE_LIFETIME: Duration = Duration::from_secs(120);
const FILE: &str = "apple-report-credential.json";
const APPLE_API: &str = "https://api.appstoreconnect.apple.com";
type Result<T> = std::result::Result<T, StoreError>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    request_id: String,
    report_config: Command,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Command {
    ShopStatus,
    ShopChallenge,
    ShopSave {
        platform: Platform,
        app_id: String,
        account_fingerprint: Option<String>,
        challenge: Uuid,
        encrypted_key: String,
        nonce: String,
        ciphertext: String,
    },
    Status,
    Challenge,
    Verify {
        app_id: String,
    },
    Open {
        app_id: String,
        challenge: Uuid,
        encrypted_key: String,
        nonce: String,
        ciphertext: String,
    },
    Save {
        app_id: String,
        challenge: Uuid,
        encrypted_key: String,
        nonce: String,
        ciphertext: String,
    },
}

struct Challenge {
    id: Uuid,
    key: RsaPrivateKey,
    expires: Instant,
}

#[derive(Default)]
pub struct State {
    directory: OnceLock<PathBuf>,
    #[cfg(windows)]
    node_id: OnceLock<String>,
    challenge: Mutex<Option<Challenge>>,
    operation: tokio::sync::Mutex<()>,
    last_status: Mutex<Option<&'static str>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Credential {
    key_id: String,
    private_key: String,
}

fn error(status: u16, code: &str, message: &str) -> StoreError {
    StoreError::new(status, code, message)
}
fn invalid() -> StoreError {
    error(
        422,
        "apple_report_credential_invalid",
        "Invalid Apple report credential",
    )
}
fn storage_error() -> StoreError {
    error(
        503,
        "apple_report_storage_unavailable",
        "Cannot read or save the node's report credential",
    )
}
fn stale_challenge() -> StoreError {
    error(
        409,
        "apple_report_challenge_expired",
        "Request a new credential challenge",
    )
}
fn valid_id(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|b| b.is_ascii_alphanumeric())
}
fn read_bounded(path: &Path) -> std::io::Result<String> {
    let mut text = String::new();
    fs::File::open(path)?
        .take((CREDENTIAL_LIMIT + 1) as u64)
        .read_to_string(&mut text)?;
    if text.len() > CREDENTIAL_LIMIT {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(text)
}

impl State {
    pub fn configure(&self, path: &Path, _node_id: &str) {
        if let Ok(path) = path.canonicalize() {
            if let Some(directory) = path.parent() {
                let _ = self.directory.set(directory.to_path_buf());
            }
        }
        #[cfg(windows)]
        if !_node_id.is_empty()
            && _node_id.len() <= 128
            && _node_id
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || v == b'-' || v == b'_')
        {
            let _ = self.node_id.set(_node_id.to_owned());
        }
    }
    #[cfg(not(windows))]
    pub(crate) fn credential_directory(&self) -> Result<PathBuf> {
        let directory = self.directory.get().ok_or_else(storage_error)?;
        if directory.canonicalize().ok().as_ref() != Some(directory) {
            return Err(storage_error());
        }
        Ok(directory.clone())
    }
    #[cfg(windows)]
    pub(crate) fn credential_directory(&self) -> Result<PathBuf> {
        let node_id = self.node_id.get().ok_or_else(storage_error)?;
        let mut directory = local_app_data()?;
        for segment in ["Testflying", "StoreConnector", node_id.as_str()] {
            directory = directory.join(segment);
            match fs::create_dir(&directory) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err(storage_error()),
            }
            // Reject directory junctions as well as ordinary symbolic links.
            use std::os::windows::fs::MetadataExt;
            let meta = fs::symlink_metadata(&directory).map_err(|_| storage_error())?;
            if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
                return Err(storage_error());
            }
        }
        Ok(directory)
    }
    fn path(&self) -> Result<PathBuf> {
        Ok(self.credential_directory()?.join(FILE))
    }
    fn stored(&self) -> Result<Option<Credential>> {
        let path = self.path()?;
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(metadata) if metadata.file_type().is_file() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if metadata.permissions().mode() & 0o077 != 0 {
                        return Err(storage_error());
                    }
                }
            }
            _ => return Err(storage_error()),
        }
        serde_json::from_str(&read_bounded(&path).map_err(|_| storage_error())?)
            .map(Some)
            .map_err(|_| storage_error())
    }
    fn persist(&self, credential: &Credential) -> Result<()> {
        let path = self.path()?;
        // Reject preexisting symlinks and malformed or publicly readable files.
        self.stored()?;
        let mut candidate = NamedTempFile::new_in(path.parent().ok_or_else(storage_error)?)
            .map_err(|_| storage_error())?;
        serde_json::to_writer(&mut candidate, credential).map_err(|_| storage_error())?;
        candidate.flush().map_err(|_| storage_error())?;
        candidate
            .as_file()
            .sync_all()
            .map_err(|_| storage_error())?;
        candidate.persist(path).map_err(|_| storage_error())?;
        Ok(())
    }
    fn status(&self) -> Result<Value> {
        let stored = self.stored()?.is_some();
        let last = *self.last_status.lock().unwrap();
        Ok(
            json!({"status":last.unwrap_or(if stored {"configured"} else {"verify_required"}),"reportKeyConfigured":stored}),
        )
    }
    fn report_request_path(&self, issuer: &str, app_id: &str) -> Result<PathBuf> {
        let scope = hex::encode(Sha256::digest(format!("{issuer}\0{app_id}").as_bytes()));
        Ok(self
            .credential_directory()?
            .join(format!("apple-report-request-{scope}")))
    }
    fn report_request(&self, issuer: &str, app_id: &str) -> Result<Option<String>> {
        let path = self.report_request_path(issuer, app_id)?;
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Ok(metadata) if metadata.file_type().is_file() => {
                let id = read_bounded(&path).map_err(|_| storage_error())?;
                Ok(report_request_id(&id).map(str::to_owned))
            }
            _ => Err(storage_error()),
        }
    }
    fn save_report_request(&self, issuer: &str, app_id: &str, id: &str) -> Result<()> {
        let path = self.report_request_path(issuer, app_id)?;
        self.report_request(issuer, app_id)?;
        let mut candidate = NamedTempFile::new_in(path.parent().ok_or_else(storage_error)?)
            .map_err(|_| storage_error())?;
        candidate
            .write_all(id.as_bytes())
            .map_err(|_| storage_error())?;
        candidate
            .as_file()
            .sync_all()
            .map_err(|_| storage_error())?;
        candidate.persist(path).map_err(|_| storage_error())?;
        Ok(())
    }
    async fn issue(&self) -> Result<Value> {
        let key = tokio::task::spawn_blocking(|| RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048))
            .await
            .map_err(|_| storage_error())?
            .map_err(|_| storage_error())?;
        let public = RsaPublicKey::from(&key)
            .to_public_key_der()
            .map_err(|_| storage_error())?;
        let id = Uuid::new_v4();
        *self.challenge.lock().unwrap() = Some(Challenge {
            id,
            key,
            expires: Instant::now() + CHALLENGE_LIFETIME,
        });
        Ok(
            json!({"challenge":id,"publicKey":hex::encode(public.as_bytes()),"expiresIn":CHALLENGE_LIFETIME.as_secs()}),
        )
    }
    fn decode<T: serde::de::DeserializeOwned>(
        &self,
        aad: &str,
        id: Uuid,
        encrypted_key: &str,
        nonce: &str,
        ciphertext: &str,
        limit: usize,
    ) -> Result<T> {
        if encrypted_key.len() != 512 || nonce.len() != 24 || ciphertext.len() > (limit + 16) * 2 {
            return Err(invalid());
        }
        let challenge = {
            let mut saved = self.challenge.lock().unwrap();
            if !saved
                .as_ref()
                .is_some_and(|c| c.id == id && c.expires > Instant::now())
            {
                return Err(stale_challenge());
            }
            saved.take().ok_or_else(stale_challenge)?
        };
        let encrypted_key = hex::decode(encrypted_key).map_err(|_| invalid())?;
        let key = challenge
            .key
            .decrypt_blinded(
                &mut rand::rngs::OsRng,
                Oaep::new::<Sha256>(),
                &encrypted_key,
            )
            .map_err(|_| invalid())?;
        let nonce: [u8; 12] = hex::decode(nonce)
            .map_err(|_| invalid())?
            .try_into()
            .map_err(|_| invalid())?;
        let ciphertext = hex::decode(ciphertext).map_err(|_| invalid())?;
        let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| invalid())?;
        let plaintext = cipher
            .decrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &ciphertext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| invalid())?;
        serde_json::from_slice(&plaintext).map_err(|_| invalid())
    }
}

#[cfg(windows)]
fn local_app_data() -> Result<PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr};
    use windows_sys::Win32::{
        Foundation::MAX_PATH,
        UI::Shell::{SHGetFolderPathW, CSIDL_LOCAL_APPDATA, SHGFP_TYPE_CURRENT},
    };

    let mut buffer = [0_u16; MAX_PATH as usize];
    // The compatibility API writes to our buffer and uses the running service account.
    let status = unsafe {
        SHGetFolderPathW(
            ptr::null_mut(),
            CSIDL_LOCAL_APPDATA as i32,
            ptr::null_mut(),
            SHGFP_TYPE_CURRENT as u32,
            buffer.as_mut_ptr(),
        )
    };
    if status != 0 {
        return Err(storage_error());
    }
    let length = buffer
        .iter()
        .position(|&value| value == 0)
        .ok_or_else(storage_error)?;
    let path = PathBuf::from(OsString::from_wide(&buffer[..length]));
    if !path.is_absolute() {
        return Err(storage_error());
    }
    path.canonicalize().map_err(|_| storage_error())
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn credential_is_bound_to_node_and_app_and_cannot_be_replayed() {
        let state = State::default();
        let challenge = state.issue().await.unwrap();
        let id: Uuid = serde_json::from_value(challenge["challenge"].clone()).unwrap();
        let key = [42; 32];
        let nonce = [13; 12];
        let encrypted_key = {
            let guard = state.challenge.lock().unwrap();
            RsaPublicKey::from(&guard.as_ref().unwrap().key)
                .encrypt(&mut rand::rngs::OsRng, Oaep::new::<Sha256>(), &key)
                .unwrap()
        };
        let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
        let ciphertext = cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: br#"{"keyId":"FIXTURE","privateKey":"fixture"}"#,
                    aad: format!("testflying-apple-report-v1:node:123:{id}").as_bytes(),
                },
            )
            .unwrap();
        let key = hex::encode(encrypted_key);
        let nonce = hex::encode(nonce);
        let ciphertext = hex::encode(ciphertext);
        let saved: Credential = state
            .decode(
                &format!("testflying-apple-report-v1:node:123:{id}"),
                id,
                &key,
                &nonce,
                &ciphertext,
                CREDENTIAL_LIMIT,
            )
            .unwrap();
        assert_eq!(saved.key_id, "FIXTURE");
        assert_eq!(
            state
                .decode::<Credential>(
                    &format!("testflying-apple-report-v1:node:123:{id}"),
                    id,
                    &key,
                    &nonce,
                    &ciphertext,
                    CREDENTIAL_LIMIT,
                )
                .err()
                .unwrap()
                .code,
            "apple_report_challenge_expired"
        );

        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("connector.json");
        fs::write(&config, b"original configuration").unwrap();
        state.configure(&config, "node");
        state.persist(&saved).unwrap();
        assert_eq!(fs::read(&config).unwrap(), b"original configuration");
        let reopened = State::default();
        reopened.configure(&config, "node");
        assert_eq!(reopened.stored().unwrap().unwrap().key_id, "FIXTURE");
    }

    #[tokio::test]
    async fn one_time_open_saves_only_the_apple_request_id_and_cannot_duplicate_it() {
        use axum::{
            extract::{Path as RoutePath, State as RouteState},
            routing::{get, post},
            Json, Router,
        };
        use std::sync::Arc;

        let created = Arc::new(Mutex::new(Vec::<String>::new()));
        let app = Router::new()
            .route("/v1/apps/{app_id}/analyticsReportRequests", get(
                |RoutePath(app_id): RoutePath<String>, RouteState(created): RouteState<Arc<Mutex<Vec<String>>>>| async move {
                    let requests = if created.lock().unwrap().contains(&app_id) {
                        vec![json!({"id":format!("request-{app_id}"),"attributes":{"accessType":"ONGOING","stoppedDueToInactivity":false}})]
                    } else {
                        Vec::new()
                    };
                    Json(json!({"data":requests}))
                },
            ))
            .route("/v1/analyticsReportRequests", post(
                |RouteState(created): RouteState<Arc<Mutex<Vec<String>>>>, Json(payload): Json<Value>| async move {
                    assert_eq!(payload["data"]["type"], "analyticsReportRequests");
                    assert_eq!(payload["data"]["attributes"]["accessType"], "ONGOING");
                    assert_eq!(payload["data"]["relationships"]["app"]["data"]["type"], "apps");
                    let id = payload["data"]["relationships"]["app"]["data"]["id"].as_str().unwrap();
                    if id == "102" {
                        return (StatusCode::FORBIDDEN, Json(json!({})));
                    }
                    created.lock().unwrap().push(id.to_owned());
                    if id == "103" {
                        (StatusCode::CONFLICT, Json(json!({})))
                    } else {
                        (StatusCode::CREATED, Json(json!({"data":{"id":format!("request-{id}")}})))
                    }
                },
            ))
            .with_state(created.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = apple_report_client().unwrap();
        let (id, status) = open_ongoing_report(&client, &origin, "101", "temporary-fixture-admin")
            .await
            .unwrap();
        assert_eq!((id.as_str(), status), ("request-101", "report_opened"));
        assert_eq!(
            open_ongoing_report(&client, &origin, "101", "fixture")
                .await
                .unwrap(),
            (id.clone(), "ready")
        );
        assert_eq!(
            open_ongoing_report(&client, &origin, "102", "fixture")
                .await
                .unwrap_err()
                .code,
            "apple_report_admin_required"
        );
        assert_eq!(
            open_ongoing_report(&client, &origin, "103", "fixture")
                .await
                .unwrap(),
            ("request-103".into(), "ready")
        );
        assert_eq!(*created.lock().unwrap(), ["101", "103"]);

        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("connector.json");
        fs::write(&config, b"fixture config").unwrap();
        let state = State::default();
        state.configure(&config, "fixture-node");
        state
            .persist(&Credential {
                key_id: "SALES".into(),
                private_key: "sales-fixture".into(),
            })
            .unwrap();
        state.save_report_request("team", "101", &id).unwrap();
        assert_eq!(
            fs::read_to_string(state.report_request_path("team", "101").unwrap()).unwrap(),
            id
        );
        let reopened = State::default();
        reopened.configure(&config, "fixture-node");
        assert_eq!(
            reopened.report_request("team", "101").unwrap().as_deref(),
            Some(id.as_str())
        );
        assert_eq!(reopened.report_request("other-team", "101").unwrap(), None);
        assert_eq!(reopened.report_request("team", "103").unwrap(), None);
        assert_eq!(reopened.stored().unwrap().unwrap().key_id, "SALES");
        server.abort();
        let _ = server.await;
    }
}

impl Executor {
    pub(crate) async fn execute_report_config(&self, request: Request) -> StoreReply {
        let _active = self.upgrade.active();
        let result = self.report_config_command(request.report_config).await;
        StoreReply::from_result(request.request_id, result)
    }

    async fn report_config_command(&self, command: Command) -> Result<Value> {
        let state = &self.report_config;
        let _operation = state.operation.try_lock().map_err(|_| {
            error(
                409,
                "apple_report_busy",
                "The node is processing another report configuration request",
            )
        })?;
        let command = match command {
            Command::ShopStatus => return Ok(self.shop_status()),
            Command::ShopChallenge => return state.issue().await,
            Command::ShopSave {
                platform,
                app_id,
                account_fingerprint,
                challenge,
                encrypted_key,
                nonce,
                ciphertext,
            } => {
                let candidate: crate::shop_credentials::Credential = state.decode(
                    &format!(
                        "testflying-shop-credential-v1:{}:{platform}:{app_id}:{challenge}",
                        self.config.connector_id
                    ),
                    challenge,
                    &encrypted_key,
                    &nonce,
                    &ciphertext,
                    crate::shop_credentials::LIMIT,
                )?;
                self.save_shop_credential(
                    platform,
                    &app_id,
                    account_fingerprint.as_deref(),
                    candidate,
                )
                .await?;
                return Ok(self.shop_status());
            }
            report => report,
        };
        if !self.supports_platform(Platform::Ios) || self.apple_issuer().is_none() {
            return Err(error(
                422,
                "apple_report_ios_required",
                "This node has no iOS team configuration",
            ));
        }
        let opening = matches!(&command, Command::Open { .. });
        match command {
            Command::ShopStatus | Command::ShopChallenge | Command::ShopSave { .. } => {
                unreachable!()
            }
            Command::Status => state.status(),
            Command::Challenge => state.issue().await,
            Command::Verify { app_id } => {
                let credential = self.report_credential()?;
                let result = self.verify_apple_reports(&app_id, &credential).await;
                if let Ok(status) = result {
                    *state.last_status.lock().unwrap() = Some(status);
                }
                result?;
                state.status()
            }
            Command::Save {
                app_id,
                challenge,
                encrypted_key,
                nonce,
                ciphertext,
            }
            | Command::Open {
                app_id,
                challenge,
                encrypted_key,
                nonce,
                ciphertext,
            } => {
                let purpose = if opening {
                    "testflying-apple-report-open-v1"
                } else {
                    "testflying-apple-report-v1"
                };
                let credential = state.decode(
                    &format!(
                        "{purpose}:{}:{app_id}:{challenge}",
                        self.config.connector_id
                    ),
                    challenge,
                    &encrypted_key,
                    &nonce,
                    &ciphertext,
                    CREDENTIAL_LIMIT,
                )?;
                if opening {
                    let token = self.report_token(&credential)?;
                    drop(credential);
                    let (request_id, status) =
                        open_ongoing_report(&apple_report_client()?, APPLE_API, &app_id, &token)
                            .await?;
                    let issuer = self.apple_issuer().ok_or_else(invalid)?;
                    state.save_report_request(&issuer, &app_id, &request_id)?;
                    *state.last_status.lock().unwrap() = Some("ready");
                    let mut result = state.status()?;
                    result["status"] = json!(status);
                    return Ok(result);
                }
                let status = self.verify_apple_reports(&app_id, &credential).await?;
                state.persist(&credential)?;
                *state.last_status.lock().unwrap() = Some(status);
                state.status()
            }
        }
    }

    fn report_credential(&self) -> Result<Credential> {
        let state = &self.report_config;
        if let Some(credential) = state.stored()? {
            return Ok(credential);
        }
        if let Some((key_id, private_key)) = self.shop_apple_key() {
            return Ok(Credential {
                key_id,
                private_key,
            });
        }
        let provider = &self.config.provider;
        let path = Path::new(
            provider
                .apple_private_key_path
                .as_deref()
                .ok_or_else(invalid)?,
        );
        let path = if path.is_absolute() {
            path.to_owned()
        } else {
            state.directory.get().ok_or_else(storage_error)?.join(path)
        };
        Ok(Credential {
            key_id: provider.apple_key_id.clone().ok_or_else(invalid)?,
            private_key: read_bounded(&path).map_err(|_| storage_error())?,
        })
    }

    pub(crate) fn apple_analytics_token(&self) -> Result<String> {
        self.report_token(&self.report_credential()?)
    }

    pub(crate) fn saved_apple_report_request(&self, app_id: &str) -> Option<String> {
        let issuer = self.apple_issuer()?;
        self.report_config
            .report_request(&issuer, app_id)
            .ok()
            .flatten()
    }

    fn report_token(&self, credential: &Credential) -> Result<String> {
        if !valid_id(&credential.key_id, 40) {
            return Err(invalid());
        }
        let issuer = self.apple_issuer().ok_or_else(invalid)?;
        let key =
            EncodingKey::from_ec_pem(credential.private_key.as_bytes()).map_err(|_| invalid())?;
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(credential.key_id.clone());
        let now = store_protocol::upload::now()?;
        encode(
            &header,
            &json!({"iss":issuer,"iat":now,"exp":now+300,"aud":"appstoreconnect-v1"}),
            &key,
        )
        .map_err(|_| invalid())
    }

    async fn verify_apple_reports(
        &self,
        app_id: &str,
        credential: &Credential,
    ) -> Result<&'static str> {
        let token = self.report_token(credential)?;
        if find_ongoing_report(&apple_report_client()?, APPLE_API, app_id, &token)
            .await?
            .is_some()
        {
            Ok("ready")
        } else {
            Ok("report_not_opened")
        }
    }
}

fn unavailable() -> StoreError {
    error(
        502,
        "apple_report_upstream_unavailable",
        "Apple reporting is temporarily unavailable",
    )
}

fn apple_report_client() -> Result<Client> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| unavailable())
}

fn report_request_id(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 160
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte)))
    .then_some(value)
}

async fn find_ongoing_report(
    client: &Client,
    origin: &str,
    app_id: &str,
    token: &str,
) -> Result<Option<String>> {
    if !valid_id(app_id, 32) || !app_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let mut first = Url::parse(&format!(
        "{origin}/v1/apps/{app_id}/analyticsReportRequests"
    ))
    .map_err(|_| unavailable())?;
    first
        .query_pairs_mut()
        .append_pair("filter[accessType]", "ONGOING")
        .append_pair("limit", "50");
    let mut url = first.clone();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..8 {
        if !seen.insert(url.clone()) {
            return Err(unavailable());
        }
        let response = client
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| unavailable())?;
        match response.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(error(
                    422,
                    "apple_report_permission_denied",
                    "Apple rejected the report key",
                ));
            }
            StatusCode::NOT_FOUND => {
                return Err(error(
                    404,
                    "apple_report_app_not_found",
                    "Apple could not find the selected app",
                ));
            }
            StatusCode::OK => {}
            _ => return Err(unavailable()),
        }
        let page = apple_report_response(response).await?;
        let requests = page["data"].as_array().ok_or_else(unavailable)?;
        if let Some(request) = requests.iter().find(|request| {
            request["attributes"]["accessType"] == "ONGOING"
                && request["attributes"]["stoppedDueToInactivity"] == false
        }) {
            let id = request["id"]
                .as_str()
                .and_then(report_request_id)
                .ok_or_else(unavailable)?;
            return Ok(Some(id.to_owned()));
        }
        let Some(next) = page["links"]["next"].as_str() else {
            return Ok(None);
        };
        url = first.join(next).map_err(|_| unavailable())?;
        if url.origin() != first.origin()
            || url.path() != first.path()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(unavailable());
        }
    }
    Err(unavailable())
}

async fn apple_report_response(mut response: reqwest::Response) -> Result<Value> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if chunk.len() > 64 * 1024 - data.len() {
            return Err(unavailable());
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| unavailable())
}

async fn open_ongoing_report(
    client: &Client,
    origin: &str,
    app_id: &str,
    token: &str,
) -> Result<(String, &'static str)> {
    if let Some(id) = find_ongoing_report(client, origin, app_id, token).await? {
        return Ok((id, "ready"));
    }
    let response = client
        .post(format!("{origin}/v1/analyticsReportRequests"))
        .bearer_auth(token)
        .json(&json!({"data":{
            "type":"analyticsReportRequests",
            "attributes":{"accessType":"ONGOING"},
            "relationships":{"app":{"data":{"type":"apps","id":app_id}}}
        }}))
        .send()
        .await
        .map_err(|_| unavailable())?;
    match response.status() {
        StatusCode::CREATED => {
            let value = apple_report_response(response).await?;
            let id = value["data"]["id"]
                .as_str()
                .and_then(report_request_id)
                .ok_or_else(unavailable)?;
            Ok((id.to_owned(), "report_opened"))
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(error(
            422,
            "apple_report_admin_required",
            "An Apple Admin key is required to open ongoing reports",
        )),
        StatusCode::NOT_FOUND => Err(error(
            404,
            "apple_report_app_not_found",
            "Apple could not find the selected app",
        )),
        StatusCode::CONFLICT => find_ongoing_report(client, origin, app_id, token)
            .await?
            .map(|id| (id, "ready"))
            .ok_or_else(|| {
                error(
                    409,
                    "apple_report_open_conflict",
                    "Verify the report status before retrying",
                )
            }),
        _ => Err(unavailable()),
    }
}
