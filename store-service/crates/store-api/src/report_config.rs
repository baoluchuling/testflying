//! Setup-session-only relay. Credential payloads are encrypted by the browser for one node.
use crate::*;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum Command {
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

fn error(status: u16, code: &str, message: &str) -> StoreError {
    StoreError::new(status, code, message)
}
fn valid_hex(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.len())
        && value.len().is_multiple_of(2)
        && value.bytes().all(|v| v.is_ascii_hexdigit())
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum ShopCommand {
    Challenge,
    Save {
        platform: Platform,
        app_id: String,
        challenge: Uuid,
        encrypted_key: String,
        nonce: String,
        ciphertext: String,
    },
}

fn shop_node(state: &ApiState, id: &str) -> Result<()> {
    let node = state.registry.get(id)?;
    if !node.enabled || node.kind != ConnectorKind::Store {
        return Err(error(
            422,
            "shop_node_unavailable",
            "Select an enabled Store Connector",
        )
        .into());
    }
    Ok(())
}

fn android_apps(state: &ApiState, id: &str) -> Result<Vec<String>> {
    let mut apps = Vec::new();
    for account in state.registry.accounts()?.into_iter().filter(|account| {
        account.platform == Platform::Android && account.enabled && account.store_connector_id == id
    }) {
        for app in state.registry.account_apps(&account.id)? {
            if app["enabled"] == true {
                if let Some(name) = app["bundleIdentifier"].as_str() {
                    apps.push(name.to_owned());
                }
            }
        }
    }
    Ok(apps)
}

pub(super) async fn shop_status(
    State(state): State<Arc<ApiState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    shop_node(&state, &id)?;
    let mut outcome = shop_dispatch(&state, &id, json!({"type":"shop_status"}), false).await?;
    outcome["androidApps"] = json!(android_apps(&state, &id)?);
    Ok(Json(outcome))
}

pub(super) async fn shop_command(
    State(state): State<Arc<ApiState>>,
    Path(id): Path<String>,
    Json(command): Json<ShopCommand>,
) -> Result<Json<Value>> {
    shop_node(&state, &id)?;
    let (action, is_challenge) = match command {
        ShopCommand::Challenge => (json!({"type":"shop_challenge"}), true),
        ShopCommand::Save {
            platform,
            app_id,
            challenge,
            encrypted_key,
            nonce,
            ciphertext,
        } => {
            let valid_app = match platform {
                Platform::Ios => app_id.is_empty(),
                Platform::Android => {
                    let apps = android_apps(&state, &id)?;
                    store_protocol::validate_identifier(&app_id).is_ok()
                        && app_id.contains('.')
                        && app_id
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_'))
                        && (apps.is_empty() || apps.contains(&app_id))
                }
            };
            if !valid_app
                || !valid_hex(&encrypted_key, 512, 512)
                || !valid_hex(&nonce, 24, 24)
                || !valid_hex(&ciphertext, 34, (32 * 1024 + 16) * 2)
            {
                return Err(error(
                    422,
                    "shop_credential_invalid",
                    "Invalid credential payload or verification app",
                )
                .into());
            }
            (
                json!({"type":"shop_save","platform":platform,"appId":app_id,"challenge":challenge,
                "accountFingerprint":state.registry.store_account_fingerprint(&id, platform)?,
                "encryptedKey":encrypted_key,"nonce":nonce,"ciphertext":ciphertext}),
                false,
            )
        }
    };
    Ok(Json(
        shop_dispatch(&state, &id, action, is_challenge).await?,
    ))
}

async fn shop_dispatch(
    state: &ApiState,
    id: &str,
    action: Value,
    challenge: bool,
) -> Result<Value> {
    let reply = state.transport.apple_report_config(id, action).await?;
    if reply.status == 200 {
        if challenge {
            if let (Some(value), Some(key)) = (
                reply.body["challenge"].as_str(),
                reply.body["publicKey"].as_str(),
            ) {
                if Uuid::parse_str(value).is_ok() && valid_hex(key, 500, 700) {
                    return Ok(json!({"challenge":value,"publicKey":key}));
                }
            }
        } else if let (Some(ios), Some(android)) = (
            reply.body["iosConfigured"].as_bool(),
            reply.body["androidConfigured"].as_bool(),
        ) {
            return Ok(json!({"iosConfigured":ios,"androidConfigured":android}));
        }
    }
    let (status, code, message) = match reply.body["error"]["code"].as_str().unwrap_or_default() {
        "shop_account_changed" => (
            409,
            "shop_account_changed",
            "密钥属于另一个商店账号，请核对节点和应用绑定。",
        ),
        "shop_credential_verification_failed" => (
            422,
            "shop_credential_verification_failed",
            "商店未通过验证，请检查密钥和应用的读取权限。",
        ),
        "shop_credential_invalid" | "apple_report_credential_invalid" => {
            (422, "shop_credential_invalid", "密钥文件或配置无效。")
        }
        "shop_credential_storage" | "apple_report_storage_unavailable" => {
            (503, "shop_credential_storage", "节点无法保存本机凭据。")
        }
        "apple_report_challenge_expired" => (
            409,
            "apple_report_challenge_expired",
            "配置已过期，请重新保存。",
        ),
        "apple_report_busy" => (
            409,
            "apple_report_busy",
            "节点正在保存其他配置，请稍后重试。",
        ),
        _ => (
            502,
            "shop_credential_invalid_reply",
            "节点未确认凭据配置，请刷新状态后重试。",
        ),
    };
    Err(error(status, code, message).into())
}

fn applications(state: &ApiState, id: &str) -> Result<Vec<Value>> {
    let node = state.registry.get(id)?;
    if node.kind != ConnectorKind::Store || !node.enabled {
        return Err(error(
            422,
            "apple_report_node_unavailable",
            "Select an enabled Store Connector",
        )
        .into());
    }
    let mut apps = Vec::new();
    for account in state.registry.accounts()?.into_iter().filter(|account| {
        account.platform == Platform::Ios
            && account.enabled
            && account.store_connector_id == id
            && account.catalog_status != "identity_changed"
    }) {
        for app in state.registry.account_apps(&account.id)? {
            if app["resolutionStatus"] == "resolved"
                && app["enabled"] == true
                && app["storeAppId"].as_str().is_some_and(|value| {
                    !value.is_empty()
                        && value.len() <= 32
                        && value.bytes().all(|b| b.is_ascii_digit())
                })
            {
                apps.push(json!({"appId":app["storeAppId"],"name":app["name"],"bundleIdentifier":app["bundleIdentifier"]}));
            }
        }
    }
    Ok(apps)
}

pub(super) async fn status(
    State(state): State<Arc<ApiState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let apps = applications(&state, &id)?;
    let mut result = dispatch(&state, &id, json!({"type":"status"}), false).await?;
    result["apps"] = json!(apps);
    result["canOpenReport"] = json!(state.transport.apple_report_open_supported(&id));
    Ok(Json(result))
}

pub(super) async fn command(
    State(state): State<Arc<ApiState>>,
    Path(id): Path<String>,
    Json(command): Json<Command>,
) -> Result<Json<Value>> {
    let apps = applications(&state, &id)?;
    let owns = |app_id: &str| apps.iter().any(|app| app["appId"] == app_id);
    let credential_action = if matches!(&command, Command::Open { .. }) {
        "open"
    } else {
        "save"
    };
    let (action, challenge) = match command {
        Command::Challenge if !apps.is_empty() => (json!({"type":"challenge"}), true),
        Command::Verify { app_id } if owns(&app_id) => {
            (json!({"type":"verify","appId":app_id}), false)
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
        } if owns(&app_id)
            && valid_hex(&encrypted_key, 512, 512)
            && valid_hex(&nonce, 24, 24)
            && valid_hex(&ciphertext, 34, 8224) =>
        {
            (
                json!({"type":credential_action,"appId":app_id,"challenge":challenge,"encryptedKey":encrypted_key,"nonce":nonce,"ciphertext":ciphertext}),
                false,
            )
        }
        _ => {
            return Err(error(
                422,
                "apple_report_config_invalid",
                "Select an iOS app on this node and provide a valid encrypted credential",
            )
            .into())
        }
    };
    Ok(Json(dispatch(&state, &id, action, challenge).await?))
}

async fn dispatch(state: &ApiState, id: &str, action: Value, challenge: bool) -> Result<Value> {
    let reply = state.transport.apple_report_config(id, action).await?;
    if reply.status != 200 {
        let upstream = reply.body["error"]["code"].as_str().unwrap_or_default();
        let (status, code, message) = match upstream {
            "apple_report_challenge_expired" => (
                409,
                "apple_report_challenge_expired",
                "配置已过期，请重新保存",
            ),
            "apple_report_credential_invalid" => (
                422,
                "apple_report_credential_invalid",
                "报表 Key 或 .p8 文件无效",
            ),
            "apple_report_permission_denied" => (
                422,
                "apple_report_permission_denied",
                "Apple 拒绝读取报表，请检查 Key 的团队归属和报表权限",
            ),
            "apple_report_admin_required" => (
                422,
                "apple_report_admin_required",
                "Apple 要求使用同团队的 Admin Key 开通持续报表",
            ),
            "apple_report_open_conflict" => (
                409,
                "apple_report_open_conflict",
                "Apple 返回冲突，请重新验证该应用的报表状态",
            ),
            "apple_report_app_not_found" => (
                404,
                "apple_report_app_not_found",
                "Apple 未找到用于验证的应用",
            ),
            "apple_report_ios_required" => {
                (422, "apple_report_ios_required", "节点未配置 iOS 商店账号")
            }
            "apple_report_storage_unavailable" => (
                503,
                "apple_report_storage_unavailable",
                "节点无法保存或读取本机凭据",
            ),
            "apple_report_busy" => (409, "apple_report_busy", "节点正在处理另一笔报表配置"),
            _ => (
                502,
                "apple_report_upstream_unavailable",
                "暂时无法验证 Apple 报表",
            ),
        };
        return Err(error(status, code, message).into());
    }
    if challenge {
        if let (Some(value), Some(key)) = (
            reply.body["challenge"].as_str(),
            reply.body["publicKey"].as_str(),
        ) {
            if Uuid::parse_str(value).is_ok() && valid_hex(key, 500, 700) {
                return Ok(json!({"challenge":value,"publicKey":key}));
            }
        }
    } else if let (Some(status), Some(configured)) = (
        reply.body["status"].as_str(),
        reply.body["reportKeyConfigured"].as_bool(),
    ) {
        if matches!(
            status,
            "ready" | "report_opened" | "report_not_opened" | "configured" | "verify_required"
        ) {
            return Ok(json!({"status":status,"reportKeyConfigured":configured}));
        }
    }
    Err(error(
        502,
        "apple_report_invalid_reply",
        "Invalid Store Connector report configuration response",
    )
    .into())
}
