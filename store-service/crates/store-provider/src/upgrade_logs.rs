//! Upgrade manager log wire contract, scoped to Store Connectors.
use serde::{Deserialize, Serialize};
use store_protocol::logs::LogAction;

pub const MAX_UPGRADE_LOG_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpgradeLogRequest {
    pub request_id: String,
    pub upgrade_log: LogAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hour: Option<u64>,
}

pub fn upgrade_log_hour(file: &str) -> Option<u64> {
    let hour = file.strip_prefix("upgrade-")?.strip_suffix(".jsonl")?;
    if hour.len() != 10 || !hour.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    hour.parse().ok()
}
