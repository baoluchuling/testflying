use super::*;
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
    sync::RwLock,
};

pub(crate) const LIMIT: usize = 32 * 1024;
type Result<T> = std::result::Result<T, StoreError>;

#[derive(Deserialize, Serialize)]
#[serde(
    tag = "platform",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum Credential {
    Ios {
        issuer_id: String,
        key_id: String,
        private_key: String,
    },
    Android {
        service_account: Value,
    },
}

struct Active {
    credential: Credential,
    gateway: Gateway,
}

#[derive(Default)]
pub(super) struct State {
    active: RwLock<[Option<Active>; 2]>,
}

pub(super) fn index(platform: Platform) -> usize {
    match platform {
        Platform::Ios => 0,
        Platform::Android => 1,
    }
}

fn invalid() -> StoreError {
    StoreError::new(422, "shop_credential_invalid", "Invalid shop credential")
}

fn storage() -> StoreError {
    StoreError::new(
        503,
        "shop_credential_storage",
        "Cannot read or save node credential",
    )
}

fn valid_google(value: &Value) -> bool {
    value["type"] == "service_account"
        && value["client_email"]
            .as_str()
            .is_some_and(|email| email.len() <= 254 && email.ends_with(".gserviceaccount.com"))
        && value["private_key"]
            .as_str()
            .is_some_and(|key| !key.is_empty())
}

impl Executor {
    pub(super) fn gateway_for(&self, platform: Platform) -> Gateway {
        self.shop_credentials.active.read().unwrap()[index(platform)]
            .as_ref()
            .map_or_else(|| self.gateway.clone(), |active| active.gateway.clone())
    }

    pub(super) fn supports_platform(&self, platform: Platform) -> bool {
        self.config.platform_mode.supports(platform)
            || self.shop_credentials.active.read().unwrap()[index(platform)].is_some()
    }

    pub(super) fn shop_apple_key(&self) -> Option<(String, String)> {
        match &self.shop_credentials.active.read().unwrap()[0]
            .as_ref()?
            .credential
        {
            Credential::Ios {
                key_id,
                private_key,
                ..
            } => Some((key_id.clone(), private_key.clone())),
            _ => None,
        }
    }

    pub(super) fn apple_issuer(&self) -> Option<String> {
        let active = self.shop_credentials.active.read().unwrap();
        match active[0].as_ref().map(|active| &active.credential) {
            Some(Credential::Ios { issuer_id, .. }) => Some(issuer_id.clone()),
            _ => self.config.provider.apple_issuer_id.clone(),
        }
    }

    pub(super) fn shop_status(&self) -> Value {
        json!({
            "iosConfigured":self.gateway_for(Platform::Ios).account_fingerprint(Platform::Ios).is_some(),
            "androidConfigured":self.gateway_for(Platform::Android).account_fingerprint(Platform::Android).is_some(),
        })
    }

    fn shop_path(&self, platform: Platform) -> Result<PathBuf> {
        Ok(self
            .report_config
            .credential_directory()
            .map_err(|_| storage())?
            .join(format!("shop-credential-{platform}.json")))
    }

    fn shop_candidate(&self, platform: Platform, credential: Credential) -> Result<Active> {
        let mut config = self.config.provider.clone();
        config.apple_private_key_path = None;
        config.google_service_account_path = None;
        let mut google = Vec::new();
        let (apple_pem, google_json) = match (&credential, platform) {
            (
                Credential::Ios {
                    issuer_id,
                    key_id,
                    private_key,
                },
                Platform::Ios,
            ) if uuid::Uuid::parse_str(issuer_id).is_ok()
                && !key_id.is_empty()
                && key_id.len() <= 40
                && key_id.bytes().all(|byte| byte.is_ascii_alphanumeric()) =>
            {
                config.apple_issuer_id = Some(issuer_id.clone());
                config.apple_key_id = Some(key_id.clone());
                (Some(private_key.as_bytes()), None)
            }
            (Credential::Android { service_account }, Platform::Android)
                if valid_google(service_account) =>
            {
                serde_json::to_writer(&mut google, service_account).map_err(|_| invalid())?;
                (None, Some(google.as_slice()))
            }
            _ => return Err(invalid()),
        };
        if config.mode != "live" {
            return Err(invalid());
        }
        let gateway = Gateway::with_credentials(
            config,
            Some(self.assets.clone()),
            self.log.clone(),
            apple_pem,
            google_json,
        )
        .map_err(|_| invalid())?
        .with_binary_assets(self.binary_assets.clone());
        Ok(Active {
            credential,
            gateway,
        })
    }

    pub fn load_shop_credentials(&self) -> Result<()> {
        for platform in [Platform::Ios, Platform::Android] {
            let path = self.shop_path(platform)?;
            match fs::symlink_metadata(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Ok(metadata)
                    if metadata.file_type().is_file() && metadata.len() <= LIMIT as u64 =>
                {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if metadata.permissions().mode() & 0o077 != 0 {
                            return Err(storage());
                        }
                    }
                }
                _ => return Err(storage()),
            }
            let mut bytes = Vec::new();
            fs::File::open(&path)
                .map_err(|_| storage())?
                .take(LIMIT as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| storage())?;
            if bytes.len() > LIMIT {
                return Err(storage());
            }
            let credential = serde_json::from_slice(&bytes).map_err(|_| storage())?;
            self.shop_credentials.active.write().unwrap()[index(platform)] =
                Some(self.shop_candidate(platform, credential)?);
        }
        Ok(())
    }

    pub(super) async fn save_shop_credential(
        &self,
        platform: Platform,
        app: &str,
        expected_account: Option<&str>,
        mut credential: Credential,
    ) -> Result<()> {
        if let Credential::Ios { issuer_id, .. } = &mut credential {
            if issuer_id.is_empty() {
                *issuer_id = self.apple_issuer().ok_or_else(invalid)?;
            }
        }
        let candidate = self.shop_candidate(platform, credential)?;
        let previous = self.gateway_for(platform).account_fingerprint(platform);
        let fingerprint = candidate
            .gateway
            .account_fingerprint(platform)
            .ok_or_else(invalid)?;
        if previous.is_some_and(|identity| identity != fingerprint)
            || expected_account.is_some_and(|identity| identity != fingerprint)
        {
            return Err(StoreError::new(
                409,
                "shop_account_changed",
                "Credential belongs to another store account",
            ));
        }
        let denied = || {
            StoreError::new(
                422,
                "shop_credential_verification_failed",
                "Store did not verify the credential and application",
            )
        };
        tokio::time::timeout(
            Duration::from_secs(25),
            candidate.gateway.verify_shop_access(platform, app),
        )
        .await
        .map_err(|_| denied())?
        .map_err(|_| denied())?;

        let path = self.shop_path(platform)?;
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(storage()),
        }
        let bytes = serde_json::to_vec(&candidate.credential).map_err(|_| storage())?;
        if bytes.len() > LIMIT {
            return Err(invalid());
        }
        let mut pending = tempfile::NamedTempFile::new_in(path.parent().ok_or_else(storage)?)
            .map_err(|_| storage())?;
        pending.write_all(&bytes).map_err(|_| storage())?;
        pending.as_file().sync_all().map_err(|_| storage())?;
        pending.persist(&path).map_err(|_| storage())?;
        self.shop_credentials.active.write().unwrap()[index(platform)] = Some(candidate);
        self.catalog.lock().await.invalidate(platform);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use p256::pkcs8::{EncodePrivateKey, LineEnding};

    #[tokio::test]
    async fn first_configuration_and_ios_rotation_validate_and_preserve_persisted_credentials() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async {
            axum::serve(
                listener,
                Router::new().route(
                    "/v1/apps",
                    get(|headers: HeaderMap| async move {
                        let token = headers[header::AUTHORIZATION]
                            .to_str()
                            .unwrap()
                            .strip_prefix("Bearer ")
                            .unwrap();
                        let header = jsonwebtoken::decode_header(token).unwrap();
                        if header.kid.as_deref() == Some("REJECTED") {
                            StatusCode::FORBIDDEN.into_response()
                        } else {
                            Json(json!({"data":[]})).into_response()
                        }
                    }),
                ),
            )
            .await
            .unwrap();
        });
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("connector.json");
        let config: ConnectorConfig = serde_json::from_value(json!({
            "connectorId":"shop-fixture", "token":"fixture-connector-token", "serverUrl":"https://example.invalid",
            "messageKey":"01".repeat(32), "uploadKey":"02".repeat(32),
            "provider":{"appleBaseUrl":endpoint},
        })).unwrap();
        fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        let executor = Executor::new(config.clone()).unwrap();
        executor
            .report_config
            .configure(&path, &config.connector_id);
        executor.load_shop_credentials().unwrap();
        assert_eq!(
            executor.shop_status(),
            json!({"iosConfigured":false,"androidConfigured":false})
        );

        let issuer = uuid::Uuid::new_v4().to_string();
        let private_key = p256::SecretKey::from_slice(&[7; 32])
            .unwrap()
            .to_pkcs8_pem(LineEnding::LF)
            .unwrap()
            .to_string();
        let credential = |issuer_id: &str, key_id: &str| Credential::Ios {
            issuer_id: issuer_id.into(),
            key_id: key_id.into(),
            private_key: private_key.clone(),
        };
        executor
            .save_shop_credential(Platform::Ios, "", None, credential(&issuer, "ORIGINAL"))
            .await
            .unwrap();
        let stored_path = executor.shop_path(Platform::Ios).unwrap();
        let old_bytes = fs::read(&stored_path).unwrap();
        let old_gateway = executor.gateway_for(Platform::Ios);
        let rejected = executor
            .save_shop_credential(Platform::Ios, "", None, credential("", "REJECTED"))
            .await
            .unwrap_err();
        assert_eq!(rejected.code, "shop_credential_verification_failed");
        let changed = executor
            .save_shop_credential(
                Platform::Ios,
                "",
                None,
                credential(&uuid::Uuid::new_v4().to_string(), "OTHER"),
            )
            .await
            .unwrap_err();
        assert_eq!(changed.code, "shop_account_changed");
        assert_eq!(fs::read(&stored_path).unwrap(), old_bytes);

        executor
            .save_shop_credential(Platform::Ios, "", None, credential("", "ROTATED"))
            .await
            .unwrap();
        assert_eq!(executor.shop_apple_key().unwrap().0, "ROTATED");
        assert_eq!(executor.apple_issuer().as_deref(), Some(issuer.as_str()));
        assert_eq!(
            executor.shop_status(),
            json!({"iosConfigured":true,"androidConfigured":false})
        );
        old_gateway
            .verify_shop_access(Platform::Ios, "")
            .await
            .unwrap();
        let restarted = Executor::new(config).unwrap();
        restarted.report_config.configure(&path, "shop-fixture");
        restarted.load_shop_credentials().unwrap();
        assert_eq!(restarted.shop_apple_key().unwrap().0, "ROTATED");
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn android_verifies_package_read_access_before_writing_and_keeps_ios_untouched() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async {
            let router = Router::new()
                .route(
                    "/token",
                    post(|| async { Json(json!({"access_token":"fixture","expires_in":3600})) }),
                )
                .route(
                    "/androidpublisher/v3/applications/{package}/reviews",
                    get(
                        |axum::extract::Path(package): axum::extract::Path<String>,
                         headers: HeaderMap| async move {
                            assert_eq!(headers[header::AUTHORIZATION], "Bearer fixture");
                            if package == "com.example.owned" {
                                Json(json!({"reviews":[]})).into_response()
                            } else {
                                StatusCode::FORBIDDEN.into_response()
                            }
                        },
                    ),
                );
            axum::serve(listener, router).await.unwrap();
        });
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("connector.json");
        let config: ConnectorConfig = serde_json::from_value(json!({
            "connectorId":"google-fixture", "token":"fixture-connector-token", "serverUrl":"https://example.invalid",
            "platformMode":"ios", "messageKey":"01".repeat(32), "uploadKey":"02".repeat(32),
            "provider":{"googleBaseUrl":endpoint,"googleTokenUrl":format!("{endpoint}/token")},
        })).unwrap();
        fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        let executor = Executor::new(config).unwrap();
        executor.report_config.configure(&path, "google-fixture");
        let pem = rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048)
            .unwrap()
            .to_pkcs8_pem(LineEnding::LF)
            .unwrap()
            .to_string();
        let credential = || Credential::Android {
            service_account: json!({
                "type":"service_account","client_email":"fixture@project.iam.gserviceaccount.com","private_key":pem,
            }),
        };
        let denied = executor
            .save_shop_credential(Platform::Android, "com.example.other", None, credential())
            .await
            .unwrap_err();
        assert_eq!(denied.code, "shop_credential_verification_failed");
        assert!(!executor.supports_platform(Platform::Android));
        assert!(!executor.shop_path(Platform::Android).unwrap().exists());
        let conflict = executor
            .save_shop_credential(
                Platform::Android,
                "com.example.owned",
                Some("different-account"),
                credential(),
            )
            .await
            .unwrap_err();
        assert_eq!(conflict.code, "shop_account_changed");
        executor
            .save_shop_credential(Platform::Android, "com.example.owned", None, credential())
            .await
            .unwrap();
        assert!(executor.supports_platform(Platform::Android));
        assert_eq!(
            executor.shop_status(),
            json!({"iosConfigured":false,"androidConfigured":true})
        );
        assert!(!executor.shop_path(Platform::Ios).unwrap().exists());
        server.abort();
        let _ = server.await;
    }
}
