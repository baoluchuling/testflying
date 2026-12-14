//! Node-local Apple reporting credentials. Only the node decrypts the browser payload.
use crate::{Executor, PlatformMode};
use aes_gcm::{
    aead::{Aead, Payload},
    Aes256Gcm, KeyInit, Nonce,
};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use rsa::{pkcs8::EncodePublicKey, Oaep, RsaPrivateKey, RsaPublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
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
    Status,
    Challenge,
    Verify {
        app_id: String,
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
    fn credential_directory(&self) -> Result<PathBuf> {
        let directory = self.directory.get().ok_or_else(storage_error)?;
        if directory.canonicalize().ok().as_ref() != Some(directory) {
            return Err(storage_error());
        }
        Ok(directory.clone())
    }
    #[cfg(windows)]
    fn credential_directory(&self) -> Result<PathBuf> {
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
    fn decode(
        &self,
        node: &str,
        app: &str,
        id: Uuid,
        encrypted_key: &str,
        nonce: &str,
        ciphertext: &str,
    ) -> Result<Credential> {
        if encrypted_key.len() != 512
            || nonce.len() != 24
            || ciphertext.len() > (CREDENTIAL_LIMIT + 16) * 2
        {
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
        let aad = format!("testflying-apple-report-v1:{node}:{app}:{id}");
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
    use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath};

    // Use the documented desktop export so the Windows package only imports approved DLLs.
    #[link(name = "ole32.dll", kind = "raw-dylib")]
    unsafe extern "system" {
        #[link_name = "CoTaskMemFree"]
        fn free_folder_path(value: *mut std::ffi::c_void);
    }

    let mut raw = ptr::null_mut();
    // Null token means the running service account, not the installing administrator.
    let status =
        unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, ptr::null_mut(), &mut raw) };
    if status < 0 || raw.is_null() {
        if !raw.is_null() {
            unsafe { free_folder_path(raw.cast()) };
        }
        return Err(storage_error());
    }
    let path = unsafe {
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1;
        }
        let value = OsString::from_wide(std::slice::from_raw_parts(raw, len));
        free_folder_path(raw.cast());
        PathBuf::from(value)
    };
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
        let saved = state
            .decode("node", "123", id, &key, &nonce, &ciphertext)
            .unwrap();
        assert_eq!(saved.key_id, "FIXTURE");
        assert_eq!(
            state
                .decode("node", "123", id, &key, &nonce, &ciphertext)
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
}

impl Executor {
    pub(crate) async fn execute_report_config(&self, request: Request) -> StoreReply {
        let result = self.report_config_command(request.report_config).await;
        StoreReply::from_result(request.request_id, result)
    }

    async fn report_config_command(&self, command: Command) -> Result<Value> {
        if self.config.platform_mode == PlatformMode::Android
            || self.config.provider.apple_issuer_id.is_none()
        {
            return Err(error(
                422,
                "apple_report_ios_required",
                "This node has no iOS team configuration",
            ));
        }
        let state = &self.report_config;
        let _operation = state.operation.try_lock().map_err(|_| {
            error(
                409,
                "apple_report_busy",
                "The node is processing another report configuration request",
            )
        })?;
        match command {
            Command::Status => state.status(),
            Command::Challenge => state.issue().await,
            Command::Verify { app_id } => {
                let saved = state.stored()?;
                let credential = match saved {
                    Some(value) => value,
                    None => {
                        let path = self
                            .config
                            .provider
                            .apple_private_key_path
                            .as_deref()
                            .ok_or_else(invalid)?;
                        let path = Path::new(path);
                        let path = if path.is_absolute() {
                            path.to_owned()
                        } else {
                            state.directory.get().ok_or_else(storage_error)?.join(path)
                        };
                        Credential {
                            key_id: self
                                .config
                                .provider
                                .apple_key_id
                                .clone()
                                .ok_or_else(invalid)?,
                            private_key: read_bounded(&path).map_err(|_| storage_error())?,
                        }
                    }
                };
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
            } => {
                let credential = state.decode(
                    &self.config.connector_id,
                    &app_id,
                    challenge,
                    &encrypted_key,
                    &nonce,
                    &ciphertext,
                )?;
                let status = self.verify_apple_reports(&app_id, &credential).await?;
                state.persist(&credential)?;
                *state.last_status.lock().unwrap() = Some(status);
                state.status()
            }
        }
    }

    async fn verify_apple_reports(
        &self,
        app_id: &str,
        credential: &Credential,
    ) -> Result<&'static str> {
        if !valid_id(&credential.key_id, 40)
            || !valid_id(app_id, 32)
            || !app_id.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(invalid());
        }
        let issuer = self
            .config
            .provider
            .apple_issuer_id
            .as_deref()
            .ok_or_else(invalid)?;
        let key =
            EncodingKey::from_ec_pem(credential.private_key.as_bytes()).map_err(|_| invalid())?;
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(credential.key_id.clone());
        let now = store_protocol::upload::now()?;
        let token = encode(
            &header,
            &json!({"iss":issuer,"iat":now,"exp":now+300,"aud":"appstoreconnect-v1"}),
            &key,
        )
        .map_err(|_| invalid())?;
        let unavailable = || {
            error(
                502,
                "apple_report_upstream_unavailable",
                "Apple report verification is temporarily unavailable",
            )
        };
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| unavailable())?;
        let mut response = client
            .get(format!(
                "https://api.appstoreconnect.apple.com/v1/apps/{app_id}/analyticsReportRequests"
            ))
            .query(&[("filter[accessType]", "ONGOING"), ("limit", "1")])
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| unavailable())?;
        match response.status().as_u16() {
            401 | 403 => {
                return Err(error(
                    422,
                    "apple_report_permission_denied",
                    "Apple rejected the report key; check its team and reporting role",
                ))
            }
            404 => {
                return Err(error(
                    404,
                    "apple_report_app_not_found",
                    "Apple could not find the selected app",
                ))
            }
            200 => {}
            _ => return Err(unavailable()),
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
            if chunk.len() > 64 * 1024 - data.len() {
                return Err(unavailable());
            }
            data.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&data).map_err(|_| unavailable())?;
        let requests = value["data"].as_array().ok_or_else(unavailable)?;
        if requests.iter().any(|r| {
            r["attributes"]["accessType"] == "ONGOING"
                && r["attributes"]["stoppedDueToInactivity"] == false
        }) {
            Ok("ready")
        } else {
            Ok("report_not_opened")
        }
    }
}
