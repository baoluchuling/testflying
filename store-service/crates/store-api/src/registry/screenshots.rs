use super::*;
use serde_json::{json, Value};
use store_protocol::upload::now;

#[derive(Default)]
pub(crate) struct FailureContext<'a> {
    pub details: Option<&'a store_protocol::screenshot_failure::FailureDetails>,
    pub approved: &'a [usize],
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScreenshotTargetInput {
    pub locale: String,
    pub page: String,
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<String>,
}

impl ScreenshotTargetInput {
    fn node_target(&self) -> store_protocol::screenshot::ScreenshotTarget {
        store_protocol::screenshot::ScreenshotTarget {
            locale: self.locale.clone(),
            page: self.page.clone(),
            device: self.device.clone(),
        }
    }
}

// Screen identity belongs to the center. Keep the node's strict three-field
// target schema unchanged and convey the index mapping in its task prompt.
fn expand_targets(platform: Platform, targets: &[ScreenshotTargetInput]) -> Result<Vec<Value>> {
    if serde_json::to_vec(targets).map_or(true, |value| value.len() > 64 * 1024) {
        return Err(StoreError::new(
            422,
            "invalid_screenshot_target",
            "Provide screenshot targets within 64 KiB",
        ));
    }
    let common: Vec<_> = targets
        .iter()
        .map(ScreenshotTargetInput::node_target)
        .collect();
    store_protocol::screenshot::validate_targets(&common)?;
    let duo = platform == Platform::Ios && targets[0].device == "foldable";
    let mut expanded = Vec::new();
    for target in targets {
        let value = serde_json::to_value(target.node_target())
            .map_err(|_| database_error(rusqlite::Error::InvalidQuery))?;
        if duo {
            let screens: &[&str] = match target.screen.as_deref() {
                None => &["inner", "outer"],
                Some("inner") => &["inner"],
                Some("outer") => &["outer"],
                _ => {
                    return Err(StoreError::new(
                        422,
                        "invalid_screenshot_target",
                        "iPhone Duo screen must be inner or outer; omit it to capture both",
                    ))
                }
            };
            for screen in screens {
                let mut value = value.clone();
                value["screen"] = json!(screen);
                expanded.push(value);
            }
        } else {
            expanded.push(value);
        }
    }
    if expanded.len() > 256 {
        return Err(StoreError::new(
            422,
            "invalid_screenshot_target",
            "Provide at most 256 screen images after Duo expansion",
        ));
    }
    Ok(expanded)
}

fn node_targets(targets: Option<&str>, prompt: String) -> Result<(Value, String)> {
    let mut targets: Value = targets
        .map(serde_json::from_str)
        .transpose()
        .map_err(|_| database_error(rusqlite::Error::InvalidQuery))?
        .unwrap_or(Value::Null);
    let mut screens = Vec::new();
    if let Some(values) = targets.as_array_mut() {
        for (index, target) in values.iter_mut().enumerate() {
            if let Some(screen) = target.as_object_mut().and_then(|v| v.remove("screen")) {
                screens.push(json!({"targetIndex":index,"screen":screen}));
            }
        }
    }
    let prompt = if screens.is_empty() {
        prompt
    } else {
        format!("{prompt}\n\n中心分配的 iPhone Duo 双屏目标映射（同一 page/locale 的重复项是不同屏幕，必须分别完成；不修改目标字段）：\n{}\ninner=内屏完全展开，默认横屏；outer=外屏关闭，默认竖屏。按以下 targetIndex 分别截图、上传和审核；原需求明确其他方向时遵循原需求。", json!(screens))
    };
    Ok((targets, prompt))
}

pub(super) fn create_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS screenshot_jobs (
            id TEXT PRIMARY KEY, connector_id TEXT NOT NULL REFERENCES connectors(id),
            integration_id TEXT NOT NULL, profile TEXT NOT NULL, prompt TEXT NOT NULL,
            status TEXT NOT NULL, created_at INTEGER NOT NULL, deadline INTEGER NOT NULL,
            lease TEXT, result TEXT, error TEXT
         );
         CREATE INDEX IF NOT EXISTS screenshot_jobs_queue
            ON screenshot_jobs(connector_id,status,created_at,id);
         CREATE TABLE IF NOT EXISTS screenshot_upload_tickets (
            job_id TEXT PRIMARY KEY REFERENCES screenshot_jobs(id) ON DELETE CASCADE,
            connector_id TEXT NOT NULL, lease TEXT NOT NULL, object_key TEXT NOT NULL UNIQUE,
            size_bytes INTEGER NOT NULL, sha256 TEXT NOT NULL, md5 TEXT NOT NULL,
            config_fingerprint TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS screenshot_app_bindings (
            platform TEXT NOT NULL CHECK(platform IN ('ios','android')),
            bundle_identifier TEXT NOT NULL,
            connector_id TEXT NOT NULL REFERENCES connectors(id),
            PRIMARY KEY(platform,bundle_identifier));",
    )
    .map_err(database_error)?;
    let columns: Vec<String> = {
        let mut statement = db
            .prepare("PRAGMA table_info(screenshot_jobs)")
            .map_err(database_error)?;
        let values = statement
            .query_map([], |row| row.get(1))
            .map_err(database_error)?;
        values
            .collect::<std::result::Result<_, _>>()
            .map_err(database_error)?
    };
    for column in ["platform", "bundle_identifier", "failure_details"] {
        if !columns.iter().any(|name| name == column) {
            db.execute(
                &format!("ALTER TABLE screenshot_jobs ADD COLUMN {column} TEXT"),
                [],
            )
            .map_err(database_error)?;
        }
    }
    if !columns.iter().any(|name| name == "targets") {
        db.execute("ALTER TABLE screenshot_jobs ADD COLUMN targets TEXT", [])
            .map_err(database_error)?;
    }
    if !columns.iter().any(|name| name == "skill_manifest") {
        db.execute(
            "ALTER TABLE screenshot_jobs ADD COLUMN skill_manifest TEXT",
            [],
        )
        .map_err(database_error)?;
    }
    if !columns
        .iter()
        .any(|name| name == "review_before_completion")
    {
        db.execute("ALTER TABLE screenshot_jobs ADD COLUMN review_before_completion INTEGER NOT NULL DEFAULT 0 CHECK(review_before_completion IN (0,1))", []).map_err(database_error)?;
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS screenshot_discarded_targets (
        job_id TEXT NOT NULL REFERENCES screenshot_jobs(id) ON DELETE CASCADE,
        target_index INTEGER NOT NULL, object_key TEXT NOT NULL, lease TEXT NOT NULL,
        PRIMARY KEY(job_id,target_index,object_key));",
    )
    .map_err(database_error)?;
    // Existing queued/running protocol-3 jobs may still contain signed historical
    // image URLs. Only jobs created under the callback protocol are eligible.
    if !columns.iter().any(|name| name == "callback_eligible") {
        db.execute("ALTER TABLE screenshot_jobs ADD COLUMN callback_eligible INTEGER NOT NULL DEFAULT 0 CHECK(callback_eligible IN (0,1))", []).map_err(database_error)?;
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS screenshot_target_tickets (
          job_id TEXT NOT NULL REFERENCES screenshot_jobs(id) ON DELETE CASCADE,
          target_index INTEGER NOT NULL, connector_id TEXT NOT NULL, lease TEXT NOT NULL,
          object_key TEXT NOT NULL UNIQUE, size_bytes INTEGER NOT NULL, sha256 TEXT NOT NULL,
          md5 TEXT NOT NULL, config_fingerprint TEXT NOT NULL, result TEXT,
          PRIMARY KEY(job_id,target_index));",
    )
    .map_err(database_error)?;
    Ok(())
}

pub(super) fn timestamp() -> Result<i64> {
    i64::try_from(now()?)
        .map_err(|_| StoreError::new(500, "invalid_clock", "System clock is invalid"))
}

pub(super) fn failure_description(db: &Connection, id: &str, code: &str) -> Result<String> {
    let (details, targets, result): (Option<String>, Option<String>, Option<String>) = db
        .query_row(
            "SELECT failure_details,targets,result FROM screenshot_jobs WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(database_error)?;
    let details = details.and_then(|v| {
        serde_json::from_str::<store_protocol::screenshot_failure::FailureDetails>(&v).ok()
    });
    let parse = |v: Option<String>| {
        v.and_then(|v| serde_json::from_str::<Value>(&v).ok())
            .unwrap_or(Value::Null)
    };
    Ok(store_protocol::screenshot_failure::summary(
        code,
        details.as_ref(),
        &parse(targets),
        &parse(result),
    ))
}

pub(super) fn expire(db: &Connection, time: i64) -> Result<()> {
    let expired: Vec<String> = {
        let mut statement = db.prepare("SELECT id FROM screenshot_jobs WHERE deadline<=?1 AND status IN ('queued','running','uploading')").map_err(database_error)?;
        let rows = statement
            .query_map([time], |r| r.get(0))
            .map_err(database_error)?;
        rows.collect::<std::result::Result<_, _>>()
            .map_err(database_error)?
    };
    db.execute(
        "UPDATE screenshot_jobs SET status='failed', prompt='', lease=NULL,
         error=CASE WHEN status='uploading' THEN 'delivery_unknown' ELSE 'job_expired' END
         WHERE deadline<=?1 AND status IN ('queued','running','uploading')",
        [time],
    )
    .map_err(database_error)?;
    for id in expired {
        super::screenshot_notifications::enqueue(db, &id, time)?;
    }
    db.execute(
        "DELETE FROM screenshot_jobs WHERE status IN ('failed','succeeded') AND COALESCE((SELECT created_at FROM screenshot_notifications WHERE job_id=screenshot_jobs.id),created_at)<=?1",
        [time.saturating_sub(7 * 86400)],
    )
    .map_err(database_error)?;
    Ok(())
}

fn invalid_lease() -> StoreError {
    StoreError::new(
        409,
        "invalid_job_lease",
        "Screenshot job is no longer assigned to this worker",
    )
}

type QueuedScreenshot = (String, String, String, Option<String>, Option<String>);

#[derive(Clone, Debug)]
pub(crate) struct ScreenshotTicket {
    pub object_key: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub md5: String,
    pub config_fingerprint: String,
    pub deadline: i64,
    pub result: Option<Value>,
}

pub(crate) fn oss_fingerprint(config: &crate::screenshot_settings::OssSettings) -> Result<String> {
    use sha2::{Digest, Sha256};
    Ok(hex::encode(Sha256::digest(
        serde_json::to_vec(config).map_err(|_| database_error(rusqlite::Error::InvalidQuery))?,
    )))
}

fn ticket_config_changed() -> StoreError {
    StoreError::new(
        409,
        "screenshot_oss_config_changed",
        "Screenshot OSS settings changed after this upload ticket was issued",
    )
}

fn check_upload_lease(
    db: &Connection,
    node: &str,
    id: &str,
    lease: &str,
    succeeded: bool,
) -> Result<Option<Value>> {
    let row: Option<(String, Option<String>, Option<String>)> = db.query_row(
        "SELECT j.status,j.lease,j.result FROM screenshot_jobs j JOIN connectors c ON c.id=j.connector_id
         WHERE j.id=?1 AND j.connector_id=?2 AND j.deadline>?3 AND c.enabled=1 AND c.mode='screenshot'
         AND EXISTS(SELECT 1 FROM integrations WHERE id=j.integration_id)",
        params![id,node,timestamp()?], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))
    ).optional().map_err(database_error)?;
    match row {
        Some((status, Some(current), _)) if status == "running" && current == lease => Ok(None),
        Some((status, _, Some(result))) if succeeded && status == "succeeded" => {
            let matches: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM screenshot_upload_tickets WHERE job_id=?1 AND connector_id=?2 AND lease=?3)",params![id,node,lease],|row|row.get(0)).map_err(database_error)?;
            if !matches {
                return Err(invalid_lease());
            }
            serde_json::from_str(&result)
                .map(Some)
                .map_err(|_| database_error(rusqlite::Error::InvalidQuery))
        }
        _ => Err(invalid_lease()),
    }
}

fn load_ticket(
    db: &Connection,
    node: &str,
    id: &str,
    lease: &str,
) -> Result<Option<ScreenshotTicket>> {
    db.query_row("SELECT t.object_key,t.size_bytes,t.sha256,t.md5,t.config_fingerprint,j.deadline FROM screenshot_upload_tickets t JOIN screenshot_jobs j ON j.id=t.job_id WHERE t.job_id=?1 AND t.connector_id=?2 AND t.lease=?3",params![id,node,lease],|row| {
        let size: i64 = row.get(1)?;
        let size_bytes = u64::try_from(size).map_err(|error| rusqlite::Error::FromSqlConversionFailure(1,rusqlite::types::Type::Integer,Box::new(error)))?;
        Ok(ScreenshotTicket {
            object_key:row.get(0)?,size_bytes,sha256:row.get(2)?,md5:row.get(3)?,config_fingerprint:row.get(4)?,deadline:row.get(5)?,result:None,
        })
    }).optional().map_err(database_error)
}
pub(super) fn check_target_lease(db: &Connection, node: &str, id: &str, lease: &str) -> Result<()> {
    let valid: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM screenshot_jobs j JOIN connectors c ON c.id=j.connector_id WHERE j.id=?1 AND j.connector_id=?2 AND j.deadline>?4 AND c.enabled=1 AND c.mode='screenshot' AND EXISTS(SELECT 1 FROM integrations WHERE id=j.integration_id) AND ((j.status='running' AND j.lease=?3) OR (j.status='succeeded' AND EXISTS(SELECT 1 FROM screenshot_target_tickets t WHERE t.job_id=j.id AND t.connector_id=?2 AND t.lease=?3))))",params![id,node,lease,timestamp()?],|r|r.get(0)).map_err(database_error)?;
    if valid {
        Ok(())
    } else {
        Err(invalid_lease())
    }
}

fn load_target_ticket(
    db: &Connection,
    node: &str,
    id: &str,
    lease: &str,
    index: usize,
) -> Result<Option<ScreenshotTicket>> {
    db.query_row("SELECT t.object_key,t.size_bytes,t.sha256,t.md5,t.config_fingerprint,j.deadline,t.result FROM screenshot_target_tickets t JOIN screenshot_jobs j ON j.id=t.job_id WHERE t.job_id=?1 AND t.connector_id=?2 AND t.lease=?3 AND t.target_index=?4",params![id,node,lease,index as i64],|row| {
        let result: Option<String> = row.get(6)?;
        let result = result.map(|v| serde_json::from_str(&v)).transpose().map_err(|e|rusqlite::Error::FromSqlConversionFailure(6,rusqlite::types::Type::Text,Box::new(e)))?;
        let size: i64 = row.get(1)?;
        let size_bytes = u64::try_from(size).map_err(|error| rusqlite::Error::FromSqlConversionFailure(1,rusqlite::types::Type::Integer,Box::new(error)))?;
        Ok(ScreenshotTicket {object_key:row.get(0)?,size_bytes,sha256:row.get(2)?,md5:row.get(3)?,config_fingerprint:row.get(4)?,deadline:row.get(5)?,result})
    }).optional().map_err(database_error)
}

fn claimable_screenshot(
    db: &Connection,
    node: &str,
    time: i64,
) -> Result<Option<QueuedScreenshot>> {
    db.query_row(
        "SELECT id,profile,prompt,platform,bundle_identifier FROM screenshot_jobs j WHERE connector_id=?1 AND status='queued'
         AND deadline>?2 AND EXISTS(SELECT 1 FROM integrations WHERE id=j.integration_id)
         AND NOT EXISTS(SELECT 1 FROM screenshot_jobs WHERE connector_id=?1
                        AND status IN ('running','uploading') AND deadline>?2)
         ORDER BY created_at,rowid LIMIT 1",
        params![node, time],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?,row.get(3)?,row.get(4)?)),
    )
    .optional()
    .map_err(database_error)
}

impl Registry {
    pub(crate) fn screenshot_target_index(
        &self,
        id: &str,
        index: Option<usize>,
    ) -> Result<Option<usize>> {
        let db = self.db.lock().unwrap();
        let targets: Option<String> = db
            .query_row(
                "SELECT targets FROM screenshot_jobs WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(database_error)?
            .flatten();
        match (targets, index) {
            (None, None) => Ok(None),
            (Some(targets), Some(index)) => {
                let targets: Vec<Value> = serde_json::from_str(&targets)
                    .map_err(|_| database_error(rusqlite::Error::InvalidQuery))?;
                if index < targets.len() {
                    Ok(Some(index))
                } else {
                    Err(StoreError::new(
                        422,
                        "invalid_target_index",
                        "targetIndex is outside the task targets",
                    ))
                }
            }
            _ => Err(StoreError::new(
                422,
                "invalid_target_index",
                "targetIndex is required only for structured screenshot tasks",
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_target_ticket(
        &self,
        node: &str,
        id: &str,
        lease: &str,
        index: usize,
        size: u64,
        sha256: &str,
        md5: &str,
        fingerprint: &str,
        key: &str,
    ) -> Result<ScreenshotTicket> {
        let mut db = self.db.lock().unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        check_target_lease(&tx, node, id, lease)?;
        if oss_fingerprint(&super::screenshot_settings::load(&tx, &self.signing_key)?.oss)?
            != fingerprint
        {
            return Err(ticket_config_changed());
        }
        if let Some(ticket) = load_target_ticket(&tx, node, id, lease, index)? {
            if ticket.result.is_some() {
                return Err(StoreError::new(
                    409,
                    "screenshot_target_completed",
                    "This target is already confirmed",
                ));
            }
            if ticket.size_bytes != size || ticket.sha256 != sha256 || ticket.md5 != md5 {
                return Err(StoreError::new(
                    409,
                    "screenshot_file_changed",
                    "This target already has a ticket for another file",
                ));
            }
            if ticket.config_fingerprint != fingerprint {
                return Err(ticket_config_changed());
            }
            return Ok(ticket);
        }
        let pending: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM screenshot_target_tickets WHERE job_id=?1 AND result IS NULL)",[id],|r|r.get(0)).map_err(database_error)?;
        if pending {
            return Err(StoreError::new(
                409,
                "screenshot_target_pending",
                "Confirm the current target before preparing another",
            ));
        }
        let size = i64::try_from(size)
            .map_err(|_| StoreError::new(422, "invalid_screenshot_metadata", "Invalid size"))?;
        tx.execute("INSERT INTO screenshot_target_tickets(job_id,target_index,connector_id,lease,object_key,size_bytes,sha256,md5,config_fingerprint) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",params![id,index as i64,node,lease,key,size,sha256,md5,fingerprint]).map_err(database_error)?;
        let ticket = load_target_ticket(&tx, node, id, lease, index)?.ok_or_else(invalid_lease)?;
        tx.commit().map_err(database_error)?;
        Ok(ticket)
    }

    pub(crate) fn target_ticket(
        &self,
        node: &str,
        id: &str,
        lease: &str,
        index: usize,
    ) -> Result<ScreenshotTicket> {
        let db = self.db.lock().unwrap();
        check_target_lease(&db, node, id, lease)?;
        load_target_ticket(&db, node, id, lease, index)?.ok_or_else(|| {
            StoreError::new(
                409,
                "screenshot_ticket_missing",
                "Prepare an upload ticket first",
            )
        })
    }

    #[cfg(test)]
    pub(crate) fn complete_target_ticket(
        &self,
        node: &str,
        id: &str,
        lease: &str,
        index: usize,
        fingerprint: &str,
        result: &Value,
    ) -> Result<Value> {
        self.complete_target_ticket_for_object(node, id, lease, index, fingerprint, result, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn complete_target_ticket_for_object(
        &self,
        node: &str,
        id: &str,
        lease: &str,
        index: usize,
        fingerprint: &str,
        result: &Value,
        object_key: Option<&str>,
    ) -> Result<Value> {
        let mut db = self.db.lock().unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        check_target_lease(&tx, node, id, lease)?;
        let ticket = load_target_ticket(&tx, node, id, lease, index)?.ok_or_else(invalid_lease)?;
        if object_key.is_some_and(|key| key != ticket.object_key) {
            return Err(StoreError::new(
                409,
                "screenshot_file_changed",
                "This upload ticket has been replaced",
            ));
        }
        let review: bool = tx
            .query_row(
                "SELECT review_before_completion FROM screenshot_jobs WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .map_err(database_error)?;
        if review && object_key.is_none() {
            return Err(StoreError::new(
                422,
                "screenshot_object_key_required",
                "Review tasks require the current objectKey",
            ));
        }
        if ticket.result.is_none() {
            let settings = super::screenshot_settings::load(&tx, &self.signing_key)?;
            if ticket.config_fingerprint != fingerprint
                || oss_fingerprint(&settings.oss)? != fingerprint
            {
                return Err(ticket_config_changed());
            }
            let targets: String = tx
                .query_row(
                    "SELECT targets FROM screenshot_jobs WHERE id=?1",
                    [id],
                    |r| r.get(0),
                )
                .map_err(database_error)?;
            let targets: Vec<Value> = serde_json::from_str(&targets)
                .map_err(|_| database_error(rusqlite::Error::InvalidQuery))?;
            let mut image = result.clone();
            image["targetIndex"] = json!(index);
            image["target"] = targets.get(index).cloned().ok_or_else(invalid_lease)?;
            tx.execute("UPDATE screenshot_target_tickets SET result=?3 WHERE job_id=?1 AND target_index=?2",params![id,index as i64,image.to_string()]).map_err(database_error)?;
            let images: Vec<Value> = {
                let mut statement = tx.prepare("SELECT result FROM screenshot_target_tickets WHERE job_id=?1 AND result IS NOT NULL ORDER BY target_index").map_err(database_error)?;
                let rows = statement
                    .query_map([id], |r| r.get::<_, String>(0))
                    .map_err(database_error)?;
                let mut images = Vec::new();
                for row in rows {
                    images.push(
                        serde_json::from_str(&row.map_err(database_error)?)
                            .map_err(|_| database_error(rusqlite::Error::InvalidQuery))?,
                    );
                }
                images
            };
            let delivered = images.len() == targets.len() && !review;
            let aggregate = json!({"images":images,"notificationStatus":if settings.notification.url.is_empty() || settings.notification.token.is_empty() {"not_configured"} else {"pending"}});
            tx.execute("UPDATE screenshot_jobs SET result=?2,status=?3,lease=CASE WHEN ?4 THEN NULL ELSE lease END WHERE id=?1",params![id,aggregate.to_string(),if delivered {"succeeded"} else {"running"},delivered]).map_err(database_error)?;
            if delivered {
                super::screenshot_notifications::enqueue(&tx, id, timestamp()?)?;
            }
        }
        let (status, result): (String, String) = tx
            .query_row(
                "SELECT status,result FROM screenshot_jobs WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(database_error)?;
        let result: Value = serde_json::from_str(&result)
            .map_err(|_| database_error(rusqlite::Error::InvalidQuery))?;
        tx.commit().map_err(database_error)?;
        let mut reply = json!({"delivered":status == "succeeded","result":result});
        if review {
            let total: String = db
                .query_row(
                    "SELECT targets FROM screenshot_jobs WHERE id=?1",
                    [id],
                    |r| r.get(0),
                )
                .map_err(database_error)?;
            let total: Vec<Value> = serde_json::from_str(&total)
                .map_err(|_| database_error(rusqlite::Error::InvalidQuery))?;
            reply["allUploaded"] = json!(reply["result"]["images"]
                .as_array()
                .is_some_and(|v| v.len() == total.len()));
            reply["requiresFinalization"] = json!(true);
        }
        Ok(reply)
    }

    pub(crate) fn screenshot_upload_lease(&self, node: &str, id: &str, lease: &str) -> Result<()> {
        check_upload_lease(&self.db.lock().unwrap(), node, id, lease, false).map(|_| ())
    }

    // Keep the lease, file metadata, and signed storage snapshot explicit at this atomic boundary.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_screenshot_ticket(
        &self,
        node: &str,
        id: &str,
        lease: &str,
        size: u64,
        sha256: &str,
        md5: &str,
        fingerprint: &str,
        key: &str,
    ) -> Result<ScreenshotTicket> {
        let mut db = self.db.lock().unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        check_upload_lease(&tx, node, id, lease, false)?;
        let stored_size = i64::try_from(size).map_err(|_| {
            StoreError::new(
                422,
                "invalid_screenshot_metadata",
                "Screenshot size is invalid",
            )
        })?;
        let deadline: i64 = tx
            .query_row(
                "SELECT deadline FROM screenshot_jobs WHERE id=?1",
                [id],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        let settings = super::screenshot_settings::load(&tx, &self.signing_key)?;
        if oss_fingerprint(&settings.oss)? != fingerprint {
            return Err(ticket_config_changed());
        }
        let ticket = if let Some(ticket) = load_ticket(&tx, node, id, lease)? {
            if ticket.size_bytes != size || ticket.sha256 != sha256 || ticket.md5 != md5 {
                return Err(StoreError::new(
                    409,
                    "screenshot_file_changed",
                    "This screenshot task already has an upload ticket for another file",
                ));
            }
            if ticket.config_fingerprint != fingerprint {
                return Err(ticket_config_changed());
            }
            ticket
        } else {
            tx.execute("INSERT INTO screenshot_upload_tickets(job_id,connector_id,lease,object_key,size_bytes,sha256,md5,config_fingerprint) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![id,node,lease,key,stored_size,sha256,md5,fingerprint]).map_err(database_error)?;
            ScreenshotTicket {
                object_key: key.into(),
                size_bytes: size,
                sha256: sha256.into(),
                md5: md5.into(),
                config_fingerprint: fingerprint.into(),
                deadline,
                result: None,
            }
        };
        tx.commit().map_err(database_error)?;
        Ok(ticket)
    }

    pub(crate) fn screenshot_ticket(
        &self,
        node: &str,
        id: &str,
        lease: &str,
    ) -> Result<ScreenshotTicket> {
        let db = self.db.lock().unwrap();
        let result = check_upload_lease(&db, node, id, lease, true)?;
        let mut ticket = load_ticket(&db, node, id, lease)?.ok_or_else(|| {
            StoreError::new(
                409,
                "screenshot_ticket_missing",
                "Prepare a screenshot upload ticket before completion",
            )
        })?;
        ticket.result = result;
        Ok(ticket)
    }

    pub(crate) fn complete_screenshot_ticket(
        &self,
        node: &str,
        id: &str,
        lease: &str,
        fingerprint: &str,
        result: &Value,
    ) -> Result<Value> {
        let mut db = self.db.lock().unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        if let Some(result) = check_upload_lease(&tx, node, id, lease, true)? {
            return Ok(result);
        }
        let ticket = load_ticket(&tx, node, id, lease)?.ok_or_else(invalid_lease)?;
        let settings = super::screenshot_settings::load(&tx, &self.signing_key)?;
        if ticket.config_fingerprint != fingerprint
            || oss_fingerprint(&settings.oss)? != fingerprint
        {
            return Err(ticket_config_changed());
        }
        let mut result = result.clone();
        result["notificationStatus"] = json!(if settings.notification.url.is_empty()
            || settings.notification.token.is_empty()
        {
            "not_configured"
        } else {
            "pending"
        });
        let changed = tx.execute("UPDATE screenshot_jobs SET status='succeeded',result=?4,error=NULL,lease=NULL WHERE id=?1 AND connector_id=?2 AND lease=?3 AND status='running' AND deadline>?5",params![id,node,lease,result.to_string(),timestamp()?]).map_err(database_error)?;
        if changed != 1 {
            return Err(invalid_lease());
        }
        super::screenshot_notifications::enqueue(&tx, id, timestamp()?)?;
        tx.commit().map_err(database_error)?;
        Ok(result)
    }

    pub(crate) fn bind_screenshot(
        &self,
        platform: Platform,
        identifier: &str,
        id: &str,
    ) -> Result<Connector> {
        self.bind_account_screenshot(platform, identifier, id)
    }
    pub(crate) fn screenshot_binding(
        &self,
        platform: Platform,
        identifier: &str,
    ) -> Result<Connector> {
        validate_identifier(identifier)?;
        let id =
            super::accounts::resolve_screenshot(&self.db.lock().unwrap(), platform, identifier)?;
        self.get(&id)
    }
    pub(crate) fn unbind_screenshot(&self, _platform: Platform, identifier: &str) -> Result<()> {
        validate_identifier(identifier)?;
        Err(StoreError::new(410, "manual_binding_removed", "Applications follow merchant catalogs; use the administrator application forwarding switch"))
    }
    #[cfg(test)]
    pub(crate) fn enqueue_screenshot(
        &self,
        access: &Integration,
        platform: Platform,
        identifier: &str,
        profile: &str,
        prompt: &str,
    ) -> Result<Value> {
        self.enqueue_screenshot_inner(access, platform, identifier, profile, prompt, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn enqueue_screenshot_v2(
        &self,
        access: &Integration,
        platform: Platform,
        identifier: &str,
        profile: &str,
        prompt: &str,
        targets: &[ScreenshotTargetInput],
    ) -> Result<Value> {
        let targets = expand_targets(platform, targets)?;
        self.enqueue_screenshot_inner(
            access,
            platform,
            identifier,
            profile,
            prompt,
            Some(
                serde_json::to_string(&targets)
                    .map_err(|_| database_error(rusqlite::Error::InvalidQuery))?,
            ),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_screenshot_inner(
        &self,
        access: &Integration,
        platform: Platform,
        identifier: &str,
        profile: &str,
        prompt: &str,
        targets: Option<String>,
    ) -> Result<Value> {
        validate_identifier(identifier)?;
        let time = timestamp()?;
        let mut db = self.db.lock().unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        expire(&tx, time)?;
        let node = super::accounts::resolve_screenshot(&tx, platform, identifier)?;
        let permitted: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM connectors WHERE id=?1 AND enabled=1 AND mode='screenshot'
                 AND EXISTS(SELECT 1 FROM integrations WHERE id=?2))",
                params![node, access.id],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        if !permitted {
            return Err(StoreError::new(
                422,
                "invalid_screenshot_connector",
                "Select an enabled Screenshot Connector",
            ));
        }
        let queued: u32 = tx
            .query_row(
                "SELECT count(*) FROM screenshot_jobs WHERE connector_id=?1 AND status='queued'",
                [&node],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        if queued >= 20 {
            return Err(StoreError::new(
                429,
                "screenshot_queue_full",
                "Screenshot Connector queue is full",
            ));
        }
        let id = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO screenshot_jobs(id,connector_id,integration_id,profile,prompt,status,created_at,deadline,platform,bundle_identifier,targets,callback_eligible)
             VALUES(?1,?2,?3,?4,?5,'queued',?6,?7,?8,?9,?10,CASE WHEN ?10 IS NOT NULL THEN 1 ELSE 0 END)",
            params![id, node, access.id, profile, prompt, time, time + 86400,platform.to_string(),identifier,targets],
        ).map_err(database_error)?;
        tx.commit().map_err(database_error)?;
        Ok(
            json!({"jobId":id,"status":"queued","connectorId":node,"platform":platform,"bundleIdentifier":identifier}),
        )
    }

    pub(crate) fn screenshot_status(&self, access: &Integration, id: &str) -> Result<Value> {
        let mut db = self.db.lock().unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        expire(&tx, timestamp()?)?;
        let job = tx.query_row(
            "SELECT connector_id,profile,status,result,error,platform,bundle_identifier,id,targets,skill_manifest FROM screenshot_jobs WHERE integration_id=?2 AND id=?1",
            params![id, access.id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
                      row.get::<_, Option<String>>(3)?, row.get::<_, Option<String>>(4)?,row.get::<_,Option<String>>(5)?,row.get::<_,Option<String>>(6)?,row.get::<_,String>(7)?,row.get::<_,Option<String>>(8)?,row.get::<_,Option<String>>(9)?)),
        ).optional().map_err(database_error)?;
        let (node, profile, status, result, error, platform, identifier, job_id, targets, skill) =
            job.ok_or_else(|| {
                StoreError::new(404, "screenshot_job_not_found", "Screenshot job not found")
            })?;
        let mut result = result
            .map(|body| serde_json::from_str::<Value>(&body))
            .transpose()
            .map_err(|_| {
                StoreError::new(500, "registry_error", "Invalid screenshot delivery record")
            })?;
        let skill = skill
            .map(|value| serde_json::from_str::<store_protocol::skill::SkillManifest>(&value))
            .transpose()
            .map_err(|_| database_error(rusqlite::Error::InvalidQuery))?;
        super::screenshot_notifications::decorate(&tx, &self.signing_key, id, &mut result)?;
        let description = error
            .as_deref()
            .map(|code| failure_description(&tx, id, code))
            .transpose()?;
        tx.commit().map_err(database_error)?;
        let profile = (!profile.is_empty()).then_some(profile);
        Ok(
            json!({"jobId":job_id,"target":targets.and_then(|v| serde_json::from_str::<Value>(&v).ok()).unwrap_or_else(|| json!([])),"connectorId":node,"platform":platform,"bundleIdentifier":identifier,"profile":profile,"status":status,"result":result,"error":description,"errorCode":error,"skill":skill}),
        )
    }

    #[cfg(test)]
    pub(crate) fn claim_screenshot(&self, node: &str) -> Result<Option<Value>> {
        self.claim_screenshot_protocol(node, false)
    }

    #[cfg(test)]
    pub(crate) fn claim_screenshot_protocol(
        &self,
        node: &str,
        current_protocol: bool,
    ) -> Result<Option<Value>> {
        self.claim_screenshot_with_skill_protocol(node, current_protocol, false)
    }

    #[cfg(test)]
    pub(crate) fn claim_screenshot_with_skill_protocol(
        &self,
        node: &str,
        current_protocol: bool,
        skill_protocol: bool,
    ) -> Result<Option<Value>> {
        self.claim_screenshot_with_timing_protocol(node, current_protocol, skill_protocol, false)
    }

    #[cfg(test)]
    pub(crate) fn claim_screenshot_with_timing_protocol(
        &self,
        node: &str,
        current_protocol: bool,
        skill_protocol: bool,
        timing_protocol: bool,
    ) -> Result<Option<Value>> {
        self.claim_screenshot_with_protocols(
            node,
            current_protocol,
            skill_protocol,
            timing_protocol,
            false,
        )
    }

    #[cfg(test)]
    pub(crate) fn claim_screenshot_with_protocols(
        &self,
        node: &str,
        current_protocol: bool,
        skill_protocol: bool,
        timing_protocol: bool,
        review_protocol: bool,
    ) -> Result<Option<Value>> {
        self.claim_screenshot_with_features(
            node,
            current_protocol,
            skill_protocol,
            timing_protocol,
            review_protocol,
            false,
        )
    }

    pub(crate) fn claim_screenshot_with_features(
        &self,
        node: &str,
        current_protocol: bool,
        skill_protocol: bool,
        timing_protocol: bool,
        review_protocol: bool,
        failure_protocol: bool,
    ) -> Result<Option<Value>> {
        let time = timestamp()?;
        let mut db = self.db.lock().unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        expire(&tx, time)?;
        let upgrading: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM store_upgrade_commands c JOIN store_upgrade_batches b ON b.id=c.batch WHERE c.node=?1 AND b.kind='screenshot' AND b.expires>?2 AND c.state NOT IN ('succeeded','rolled_back','failed','skipped','expired'))",params![node,time],|r|r.get(0)).map_err(database_error)?;
        if upgrading {
            return Ok(None);
        }
        let claimed = if let Some((id, profile, prompt, platform, identifier)) =
            claimable_screenshot(&tx, node, time)?
        {
            let skill = super::screenshot_skill::active(&tx)?;
            if skill.is_some() && !skill_protocol {
                return Err(StoreError::new(
                    409,
                    "screenshot_skill_upgrade_required",
                    "Upgrade the Screenshot Connector to skill protocol 1",
                ));
            }
            let targets: Option<String> = tx
                .query_row(
                    "SELECT targets FROM screenshot_jobs WHERE id=?1",
                    [&id],
                    |row| row.get(0),
                )
                .map_err(database_error)?;
            if targets.is_some() && !current_protocol {
                return Err(StoreError::new(
                    409,
                    "screenshot_connector_upgrade_required",
                    "Upgrade the Screenshot Connector to protocol 3",
                ));
            }
            let lease = Uuid::new_v4().to_string();
            let review = review_protocol && targets.is_some();
            let execution_seconds = if timing_protocol {
                let count = targets
                    .as_ref()
                    .map(|s| serde_json::from_str::<Vec<Value>>(s))
                    .transpose()
                    .map_err(|_| database_error(rusqlite::Error::InvalidQuery))?
                    .map_or(1, |v| v.len());
                Some(
                    super::screenshot_settings::load(&tx, &self.signing_key)?
                        .execution
                        .timeout_seconds(count)
                        .ok_or_else(|| {
                            StoreError::new(
                                500,
                                "invalid_screenshot_settings",
                                "Invalid screenshot execution policy",
                            )
                        })?,
                )
            } else {
                None
            };
            let lease_seconds = execution_seconds.map_or(1800, |seconds| {
                seconds + store_protocol::screenshot::SCREENSHOT_DELIVERY_GRACE_SECONDS
            });
            let skill_record = skill
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| database_error(rusqlite::Error::InvalidQuery))?;
            tx.execute(
                "UPDATE screenshot_jobs SET status='running', deadline=?2, lease=?3, prompt='', skill_manifest=?4,review_before_completion=?5 WHERE id=?1",
                params![id, time + lease_seconds as i64, lease,skill_record,review],
            ).map_err(database_error)?;
            let profile = (!profile.is_empty()).then_some(profile);
            let prompt = match (&platform, &identifier) {
                _ if current_protocol => prompt,
                (Some(platform), Some(identifier)) => {
                    format!("应用平台：{platform}\n应用包名 / Bundle ID：{identifier}\n\n{prompt}")
                }
                _ => prompt,
            };
            let (targets, prompt) = node_targets(targets.as_deref(), prompt)?;
            let mut reply = json!({"jobId":id,"target":targets,"platform":platform,"bundleIdentifier":identifier,"profile":profile,"prompt":prompt,"lease":lease,"skill":skill});
            if let Some(seconds) = execution_seconds {
                reply["executionTimeoutSeconds"] = json!(seconds);
            }
            if review {
                reply["reviewBeforeCompletion"] = json!(true);
            }
            if failure_protocol {
                reply["failureDetailsSupported"] = json!(true);
            }
            Some(reply)
        } else {
            None
        };
        tx.commit().map_err(database_error)?;
        drop(db);
        if let Some(job) = &claimed {
            self.logs.record(crate::logs::Event {
                name: "screenshot.claimed",
                request_id: job["jobId"].as_str().map(str::to_owned),
                connector_id: Some(node.to_owned()),
                details: json!({"jobId":job["jobId"],"executionTimeoutSeconds":job.get("executionTimeoutSeconds"),"targetCount":job["target"].as_array().map_or(1,Vec::len),"timingProtocol":timing_protocol}),
                ..Default::default()
            });
        }
        Ok(claimed)
    }

    pub(crate) fn has_claimable_screenshot(&self, node: &str) -> Result<bool> {
        Ok(claimable_screenshot(&self.db.lock().unwrap(), node, timestamp()?)?.is_some())
    }

    pub(crate) fn begin_screenshot_upload(&self, node: &str, id: &str, lease: &str) -> Result<()> {
        let time = timestamp()?;
        let mut db = self.db.lock().unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        let count = tx
            .execute(
                "UPDATE screenshot_jobs SET status='uploading', deadline=?4+120
             WHERE id=?1 AND connector_id=?2 AND lease=?3 AND status='running' AND deadline>?4
             AND EXISTS(SELECT 1 FROM integrations WHERE id=screenshot_jobs.integration_id)",
                params![id, node, lease, time],
            )
            .map_err(database_error)?;
        if count != 1 {
            return Err(invalid_lease());
        }
        tx.commit().map_err(database_error)?;
        Ok(())
    }

    pub(crate) fn finish_screenshot(
        &self,
        node: &str,
        id: &str,
        lease: &str,
        result: std::result::Result<&Value, &str>,
        phase: &str,
    ) -> Result<()> {
        self.finish_screenshot_with_details(
            node,
            id,
            lease,
            result,
            phase,
            FailureContext::default(),
        )
    }

    pub(crate) fn finish_screenshot_with_details(
        &self,
        node: &str,
        id: &str,
        lease: &str,
        result: std::result::Result<&Value, &str>,
        phase: &str,
        context: FailureContext<'_>,
    ) -> Result<()> {
        let (status, output, error) = match result {
            Ok(value) => ("succeeded", Some(value.to_string()), None),
            Err(code) => ("failed", None, Some(code)),
        };
        let details = context
            .details
            .filter(|_| error.is_some())
            .map(|d| d.sanitized(&[]));
        let details_json = details
            .as_ref()
            .map(|d| serde_json::to_string(d).expect("serializable details"));
        let mut db = self.db.lock().unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        let count = tx.execute(
                "UPDATE screenshot_jobs SET status=?4, result=COALESCE(?5,result), error=?6, lease=NULL,failure_details=?9
             WHERE id=?1 AND connector_id=?2 AND lease=?3 AND status=?7 AND deadline>?8
             AND EXISTS(SELECT 1 FROM integrations WHERE id=screenshot_jobs.integration_id)
             AND EXISTS(SELECT 1 FROM connectors WHERE id=?2 AND enabled=1 AND mode='screenshot')",
                params![id, node, lease, status, output, error, phase, timestamp()?,details_json],
            )
            .map_err(database_error)?;
        if count != 1 {
            return Err(invalid_lease());
        }
        if !context.approved.is_empty() && error != Some("codex_reported_failure") {
            return Err(StoreError::new(
                422,
                "invalid_failure",
                "Unexpected approved screenshots",
            ));
        }
        super::screenshot_notifications::enqueue_reviewed(&tx, id, timestamp()?, context.approved)?;
        tx.commit().map_err(database_error)?;
        drop(db);
        self.logs.record(crate::logs::Event {
            name: if error.is_some() {
                "screenshot.failed"
            } else {
                "screenshot.completed"
            },
            request_id: Some(id.to_owned()),
            connector_id: Some(node.to_owned()),
            status: Some(if error.is_some() { 500 } else { 200 }),
            details: json!({"jobId":id,"code":error,"failureDetails":details}),
            ..Default::default()
        });
        Ok(())
    }
}

#[cfg(test)]
mod direct_delivery_tests {
    use super::*;

    fn budget_fixture(
        target_count: usize,
    ) -> (
        Registry,
        String,
        super::super::integrations::Integration,
        String,
    ) {
        let registry = Registry::open(":memory:", "budget-fixture-signing-key-0123456789").unwrap();
        let node = registry
            .create_with_kind(
                ConnectorInput {
                    name: "Budget node".into(),
                },
                ConnectorKind::Screenshot,
            )
            .unwrap()
            .connector_id;
        let access = registry
            .issue_integration(
                serde_json::from_value(json!({"name":"Budget integration"})).unwrap(),
            )
            .unwrap();
        verified_app(&registry, "com.example.budget");
        registry
            .bind_screenshot(Platform::Ios, "com.example.budget", &node)
            .unwrap();
        let targets = (0..target_count)
            .map(|i| ScreenshotTargetInput {
                locale: "en".into(),
                page: format!("page{i}"),
                device: "phone".into(),
                screen: None,
            })
            .collect::<Vec<_>>();
        let job = registry
            .enqueue_screenshot_v2(
                &access,
                Platform::Ios,
                "com.example.budget",
                "",
                "Capture all targets",
                &targets,
            )
            .unwrap()["jobId"]
            .as_str()
            .unwrap()
            .to_owned();
        (registry, node, access, job)
    }

    #[test]
    fn failure_context_is_sanitized_and_saved_atomically_with_the_callback() {
        use store_protocol::screenshot_failure::FailureDetails;
        let (registry, node, access, job) = budget_fixture(2);
        let claim = registry
            .claim_screenshot_with_features(&node, true, false, true, true, true)
            .unwrap()
            .unwrap();
        assert_eq!(claim["failureDetailsSupported"], true);
        let details = FailureDetails {
            reason: Some("缺少系统镜像 https://example/p?secret=hidden".into()),
            goal_status: Some("blocked".into()),
            requires_finalization: true,
            ..Default::default()
        };
        assert!(registry
            .finish_screenshot_with_details(
                &node,
                &job,
                "wrong",
                Err("codex_reported_failure"),
                "running",
                FailureContext {
                    details: Some(&details),
                    approved: &[],
                },
            )
            .is_err());
        {
            let db = registry.db.lock().unwrap();
            let count: i64 = db
                .query_row(
                    "SELECT count(*) FROM screenshot_notifications WHERE job_id=?1",
                    [&job],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 0);
        }
        registry
            .finish_screenshot_with_details(
                &node,
                &job,
                claim["lease"].as_str().unwrap(),
                Err("codex_reported_failure"),
                "running",
                FailureContext {
                    details: Some(&details),
                    approved: &[],
                },
            )
            .unwrap();
        let public = registry.screenshot_status(&access, &job).unwrap();
        assert_eq!(public["errorCode"], "codex_reported_failure");
        let text = public["error"].as_str().unwrap();
        assert!(text.contains("缺少系统镜像") && text.contains("0/2") && !text.contains("hidden"));
        let db = registry.db.lock().unwrap();
        let body: String = db
            .query_row(
                "SELECT body FROM screenshot_notifications WHERE job_id=?1",
                [&job],
                |r| r.get(0),
            )
            .unwrap();
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["error"], public["error"]);
        assert_eq!(body["errorCode"], public["errorCode"]);
        assert_eq!(body["items"], json!([]));
        let stored: String = db
            .query_row(
                "SELECT failure_details FROM screenshot_jobs WHERE id=?1",
                [&job],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!stored.contains("hidden"));
    }

    #[test]
    fn supported_claims_scale_the_budget_and_legacy_claims_keep_their_old_deadline() {
        for (count, supported, seconds) in
            [(1, true, 45 * 60), (64, true, 990 * 60), (1, false, 1800)]
        {
            let (registry, node, _access, job) = budget_fixture(count);
            let before = timestamp().unwrap();
            let claim = registry
                .claim_screenshot_with_timing_protocol(&node, true, false, supported)
                .unwrap()
                .unwrap();
            let deadline: i64 = registry
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT deadline FROM screenshot_jobs WHERE id=?1",
                    [&job],
                    |r| r.get(0),
                )
                .unwrap();
            let grace = if supported {
                store_protocol::screenshot::SCREENSHOT_DELIVERY_GRACE_SECONDS as i64
            } else {
                0
            };
            assert!(
                (before + seconds + grace..=timestamp().unwrap() + seconds + grace)
                    .contains(&deadline)
            );
            if supported {
                assert_eq!(claim["executionTimeoutSeconds"], seconds);
            } else {
                assert!(claim.get("executionTimeoutSeconds").is_none());
            }
            let log: String = registry.db.lock().unwrap().query_row("SELECT details FROM center_logs WHERE event='screenshot.claimed' AND request_id=?1",[&job],|r|r.get(0)).unwrap();
            let log: Value = serde_json::from_str(&log).unwrap();
            assert_eq!(log["targetCount"], count);
            if supported {
                assert_eq!(log["executionTimeoutSeconds"], seconds);
            }
            assert!(log.get("prompt").is_none());
            registry
                .save_screenshot_settings(
                    &serde_json::from_value(
                        json!({"execution":{"preparationMinutes":0,"perImageMinutes":1}}),
                    )
                    .unwrap(),
                )
                .unwrap();
            assert_eq!(
                registry
                    .db
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT deadline FROM screenshot_jobs WHERE id=?1",
                        [&job],
                        |r| r.get::<_, i64>(0)
                    )
                    .unwrap(),
                deadline
            );
        }
    }

    #[test]
    fn long_tasks_retain_the_terminal_result_for_seven_days_after_finishing() {
        let (registry, node, access, job) = budget_fixture(1);
        let claim = registry
            .claim_screenshot_with_timing_protocol(&node, true, false, true)
            .unwrap()
            .unwrap();
        let now = timestamp().unwrap();
        registry
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE screenshot_jobs SET created_at=?2 WHERE id=?1",
                params![job, now - 8 * 86400],
            )
            .unwrap();
        registry
            .finish_screenshot(
                &node,
                &job,
                claim["lease"].as_str().unwrap(),
                Err("codex_execution_timeout"),
                "running",
            )
            .unwrap();
        assert_eq!(
            registry.screenshot_status(&access, &job).unwrap()["errorCode"],
            "codex_execution_timeout"
        );
        let db = registry.db.lock().unwrap();
        db.execute(
            "UPDATE screenshot_notifications SET created_at=?2 WHERE job_id=?1",
            params![job, now - 8 * 86400],
        )
        .unwrap();
        expire(&db, now).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM screenshot_jobs WHERE id=?1",
                [&job],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    }

    fn verified_app(registry: &Registry, identifier: &str) {
        let store = registry
            .create(ConnectorInput {
                name: "Verified screenshot app account".into(),
            })
            .unwrap();
        registry
            .ingest_catalog(
                &store.connector_id,
                &registry.token(&store),
                true,
                &store_protocol::catalog::CatalogReport {
                    schema_version: 1,
                    report_id: Uuid::new_v4().to_string(),
                    platform: Platform::Ios,
                    status: store_protocol::catalog::CatalogStatus::Ready,
                    account_fingerprint: Some("a".repeat(64)),
                    apps: vec![store_protocol::catalog::CatalogApp {
                        bundle_identifier: identifier.into(),
                        name: "Fixture".into(),
                        store_app_id: None,
                    }],
                    error_code: None,
                },
            )
            .unwrap();
    }

    #[test]
    fn reviewed_images_can_be_replaced_until_explicit_idempotent_final_submission() {
        for count in [1, 2] {
            let (registry, node, access, job) = budget_fixture(count);
            let claim = registry
                .claim_screenshot_with_protocols(&node, true, false, true, true)
                .unwrap()
                .unwrap();
            assert_eq!(claim["reviewBeforeCompletion"], true);
            let lease = claim["lease"].as_str().unwrap();
            let fp = oss_fingerprint(&registry.screenshot_settings().unwrap().oss).unwrap();
            assert_eq!(
                registry
                    .finish_reviewed_screenshot(&node, &job, lease)
                    .unwrap_err()
                    .code,
                "screenshot_targets_incomplete"
            );
            for index in 0..count {
                let key = format!("materials/old{index}.png");
                registry
                    .prepare_target_ticket(
                        &node,
                        &job,
                        lease,
                        index,
                        64,
                        &"a".repeat(64),
                        &"b".repeat(32),
                        &fp,
                        &key,
                    )
                    .unwrap();
                let image = json!({"imageUrl":format!("https://cdn.fixture/old{index}.png"),"sha256":"a".repeat(64)});
                assert_eq!(
                    registry
                        .complete_target_ticket(&node, &job, lease, index, &fp, &image)
                        .unwrap_err()
                        .code,
                    "screenshot_object_key_required"
                );
                let result = registry
                    .complete_target_ticket_for_object(
                        &node,
                        &job,
                        lease,
                        index,
                        &fp,
                        &image,
                        Some(&key),
                    )
                    .unwrap();
                assert_eq!(result["delivered"], false);
                assert_eq!(result["allUploaded"], index + 1 == count);
            }
            assert_eq!(
                registry.screenshot_status(&access, &job).unwrap()["status"],
                "running"
            );
            let notifications = || {
                registry
                    .db
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT count(*) FROM screenshot_notifications WHERE job_id=?1",
                        [&job],
                        |r| r.get::<_, i64>(0),
                    )
                    .unwrap()
            };
            assert_eq!(notifications(), 0);
            assert!(registry
                .discard_screenshot_target(&node, &job, "wrong-lease", 0, "materials/old0.png")
                .is_err());
            assert!(registry
                .discard_screenshot_target("wrong-node", &job, lease, 0, "materials/old0.png")
                .is_err());
            let removed = registry
                .discard_screenshot_target(&node, &job, lease, 0, "materials/old0.png")
                .unwrap();
            assert_eq!(
                removed["result"]["images"].as_array().unwrap().len(),
                count - 1
            );
            assert_eq!(
                registry
                    .discard_screenshot_target(&node, &job, lease, 0, "materials/old0.png")
                    .unwrap(),
                removed
            );
            assert!(registry
                .finish_reviewed_screenshot(&node, &job, lease)
                .is_err());
            registry
                .prepare_target_ticket(
                    &node,
                    &job,
                    lease,
                    0,
                    64,
                    &"c".repeat(64),
                    &"d".repeat(32),
                    &fp,
                    "materials/new0.png",
                )
                .unwrap();
            assert_eq!(
                registry
                    .complete_target_ticket_for_object(
                        &node,
                        &job,
                        lease,
                        0,
                        &fp,
                        &json!({}),
                        Some("materials/old0.png")
                    )
                    .unwrap_err()
                    .code,
                "screenshot_file_changed"
            );
            let replacement = registry
                .complete_target_ticket_for_object(
                    &node,
                    &job,
                    lease,
                    0,
                    &fp,
                    &json!({"imageUrl":"https://cdn.fixture/new0.png","sha256":"c".repeat(64)}),
                    Some("materials/new0.png"),
                )
                .unwrap();
            assert_eq!(replacement["allUploaded"], true);
            let repeated_old = registry
                .discard_screenshot_target(&node, &job, lease, 0, "materials/old0.png")
                .unwrap();
            assert_eq!(
                repeated_old["result"]["images"][0]["imageUrl"],
                "https://cdn.fixture/new0.png"
            );
            assert_eq!(notifications(), 0);
            let done = registry
                .finish_reviewed_screenshot(&node, &job, lease)
                .unwrap();
            assert_eq!(done["delivered"], true);
            assert_eq!(
                registry
                    .finish_reviewed_screenshot(&node, &job, lease)
                    .unwrap(),
                done
            );
            assert_eq!(notifications(), 1);
            assert!(registry
                .discard_screenshot_target(&node, &job, lease, 0, "materials/new0.png")
                .is_err());
            assert!(registry
                .finish_reviewed_screenshot(&node, &job, "other-lease")
                .is_err());
            let callback: String = registry
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT body FROM screenshot_notifications WHERE job_id=?1",
                    [&job],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!callback.contains("old0.png"));
            assert!(callback.contains("new0.png"));
        }
    }

    #[test]
    fn partial_review_only_notifies_approved_images() {
        let (registry, node, access, job) = budget_fixture(3);
        let claim = registry
            .claim_screenshot_with_protocols(&node, true, false, true, true)
            .unwrap()
            .unwrap();
        let lease = claim["lease"].as_str().unwrap();
        let fp = oss_fingerprint(&registry.screenshot_settings().unwrap().oss).unwrap();
        for index in 0..2 {
            let key = format!("materials/{index}.png");
            registry
                .prepare_target_ticket(
                    &node,
                    &job,
                    lease,
                    index,
                    64,
                    &"a".repeat(64),
                    &"b".repeat(32),
                    &fp,
                    &key,
                )
                .unwrap();
            let image =
                json!({"imageUrl":format!("https://cdn.fixture/{key}"),"sha256":"a".repeat(64)});
            registry
                .complete_target_ticket_for_object(
                    &node,
                    &job,
                    lease,
                    index,
                    &fp,
                    &image,
                    Some(&key),
                )
                .unwrap();
        }
        let fail = |approved: &[usize]| {
            registry.finish_screenshot_with_details(
                &node,
                &job,
                lease,
                Err("codex_reported_failure"),
                "running",
                FailureContext {
                    details: None,
                    approved,
                },
            )
        };
        assert!(fail(&[1, 2]).is_err());
        assert!(fail(&[1, 1]).is_err());
        fail(&[1]).unwrap();
        let public = registry.screenshot_status(&access, &job).unwrap();
        assert_eq!(public["status"], "failed");
        assert_eq!(public["result"]["images"].as_array().unwrap().len(), 2);
        let callback: String = registry
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT body FROM screenshot_notifications WHERE job_id=?1",
                [&job],
                |r| r.get(0),
            )
            .unwrap();
        let callback: Value = serde_json::from_str(&callback).unwrap();
        assert_eq!(callback["status"], "partial");
        assert_eq!(callback["errorCode"], "codex_reported_failure");
        assert_eq!(callback["items"].as_array().unwrap().len(), 1);
        assert_eq!(
            callback["items"][0]["url"],
            "https://cdn.fixture/materials/1.png"
        );
    }

    #[test]
    fn unfinished_review_failure_keeps_candidates_for_diagnostics_but_never_notifies_them() {
        let (registry, node, access, job) = budget_fixture(2);
        let claim = registry
            .claim_screenshot_with_protocols(&node, true, false, true, true)
            .unwrap()
            .unwrap();
        let lease = claim["lease"].as_str().unwrap();
        let fp = oss_fingerprint(&registry.screenshot_settings().unwrap().oss).unwrap();
        registry
            .prepare_target_ticket(
                &node,
                &job,
                lease,
                0,
                64,
                &"a".repeat(64),
                &"b".repeat(32),
                &fp,
                "materials/unreviewed.png",
            )
            .unwrap();
        registry
            .complete_target_ticket_for_object(
                &node,
                &job,
                lease,
                0,
                &fp,
                &json!({"imageUrl":"https://cdn.fixture/unreviewed.png","sha256":"a".repeat(64)}),
                Some("materials/unreviewed.png"),
            )
            .unwrap();
        registry
            .finish_screenshot(&node, &job, lease, Err("capture_failed"), "running")
            .unwrap();
        assert_eq!(
            registry.screenshot_status(&access, &job).unwrap()["result"]["images"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let callback: String = registry
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT body FROM screenshot_notifications WHERE job_id=?1",
                [&job],
                |r| r.get(0),
            )
            .unwrap();
        let callback: Value = serde_json::from_str(&callback).unwrap();
        assert_eq!(callback["status"], "failed");
        assert_eq!(callback["items"], json!([]));
    }

    #[test]
    fn expired_failure_lease_cannot_write_before_expiration_sweep() {
        let (registry, node, job, lease, _) = ticket_fixture();
        registry
            .db
            .lock()
            .unwrap()
            .execute("UPDATE screenshot_jobs SET deadline=0 WHERE id=?1", [&job])
            .unwrap();
        assert_eq!(
            registry
                .finish_screenshot(&node, &job, &lease, Err("capture_failed"), "running")
                .unwrap_err()
                .code,
            "invalid_job_lease"
        );
        let status: String = registry
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT status FROM screenshot_jobs WHERE id=?1",
                [&job],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "running");
    }

    #[test]
    fn structured_partial_delivery_survives_reopen_and_later_failure() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("screenshots.sqlite");
        let key = "persisted-delivery-fixture-signing-key-0123456789";
        let registry = Registry::open(&path, key).unwrap();
        let node = registry
            .create_with_kind(
                ConnectorInput {
                    name: "Persistent node".into(),
                },
                ConnectorKind::Screenshot,
            )
            .unwrap()
            .connector_id;
        let access = registry
            .issue_integration(
                serde_json::from_value(json!({"name":"Persistent integration"})).unwrap(),
            )
            .unwrap();
        verified_app(&registry, "com.example.persisted");
        registry
            .bind_screenshot(Platform::Ios, "com.example.persisted", &node)
            .unwrap();
        let targets = serde_json::from_value::<Vec<ScreenshotTargetInput>>(json!([
            {"locale":"en-US","page":"first","device":"phone"},
            {"locale":"en-US","page":"second","device":"phone"}
        ]))
        .unwrap();
        let job = registry
            .enqueue_screenshot_v2(
                &access,
                Platform::Ios,
                "com.example.persisted",
                "",
                "Capture",
                &targets,
            )
            .unwrap();
        let id = job["jobId"].as_str().unwrap();
        let claim = registry
            .claim_screenshot_protocol(&node, true)
            .unwrap()
            .unwrap();
        let lease = claim["lease"].as_str().unwrap();
        let fp = oss_fingerprint(&registry.screenshot_settings().unwrap().oss).unwrap();
        registry
            .prepare_target_ticket(
                &node,
                id,
                lease,
                0,
                64,
                &"a".repeat(64),
                &"b".repeat(32),
                &fp,
                "screenshots/persistent-first.png",
            )
            .unwrap();
        let first = registry
            .complete_target_ticket(
                &node,
                id,
                lease,
                0,
                &fp,
                &json!({"imageUrl":"https://cdn.example/first.png","sha256":"a".repeat(64)}),
            )
            .unwrap();
        assert_eq!(first["delivered"], false);
        drop(registry);
        let registry = Registry::open(&path, key).unwrap();
        let status = registry.screenshot_status(&access, id).unwrap();
        assert_eq!(status["result"], first["result"]);
        assert_eq!(status["status"], "running");
        assert!(registry
            .target_ticket(&node, id, lease, 0)
            .unwrap()
            .result
            .is_some());
        registry
            .prepare_target_ticket(
                &node,
                id,
                lease,
                1,
                64,
                &"a".repeat(64),
                &"b".repeat(32),
                &fp,
                "screenshots/persistent-second.png",
            )
            .unwrap();
        registry
            .finish_screenshot(&node, id, lease, Err("capture_failed"), "running")
            .unwrap();
        drop(registry);
        let registry = Registry::open(&path, key).unwrap();
        let failed = registry.screenshot_status(&access, id).unwrap();
        assert!(Uuid::parse_str(id).is_ok());
        assert_eq!(failed["jobId"], id);
        assert_eq!(failed["status"], "failed");
        assert_eq!(failed["errorCode"], "capture_failed");
        assert!(failed["error"].as_str().unwrap().contains("截图采集未完成"));
        assert_eq!(failed["result"]["images"], first["result"]["images"]);
        assert_eq!(failed["result"]["notificationStatus"], "not_configured");
        assert!(failed["result"]["notificationError"].is_null());
        assert!(failed["result"]["notificationResults"].is_null());
        let body: String = registry
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT body FROM screenshot_notifications WHERE job_id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["status"], "partial");
        assert_eq!(body["items"].as_array().unwrap().len(), 1);
        assert_eq!(failed["result"]["images"][0]["targetIndex"], 0);
        assert!(registry.target_ticket(&node, id, lease, 1).is_err());
        assert_eq!(
            registry
                .complete_target_ticket(&node, id, lease, 1, &fp, &json!({}))
                .unwrap_err()
                .code,
            "invalid_job_lease"
        );
    }

    #[test]
    fn duo_expansion_preserves_keys_bounds_and_legacy_node_schema() {
        let targets: Vec<ScreenshotTargetInput> = serde_json::from_value(json!([
            {"locale":"en","page":"home","device":"foldable"},
            {"locale":"ja","page":"details","device":"foldable"}
        ]))
        .unwrap();
        let expanded = expand_targets(Platform::Ios, &targets).unwrap();
        assert_eq!(expanded.len(), 4);
        for (index, screen) in ["inner", "outer", "inner", "outer"].iter().enumerate() {
            assert_eq!(expanded[index]["screen"], *screen);
            assert_eq!(expanded[index]["page"], targets[index / 2].page);
            assert_eq!(expanded[index]["locale"], targets[index / 2].locale);
        }
        let (claim, prompt) =
            node_targets(Some(&json!(expanded).to_string()), "原始要求".into()).unwrap();
        // The exact strict type used by deployed nodes must still deserialize.
        let old_node: Vec<store_protocol::screenshot::ScreenshotTarget> =
            serde_json::from_value(claim).unwrap();
        assert_eq!(
            old_node,
            vec![
                targets[0].node_target(),
                targets[0].node_target(),
                targets[1].node_target(),
                targets[1].node_target()
            ]
        );
        let mapping: Value = serde_json::from_str(prompt.lines().nth(3).unwrap()).unwrap();
        assert_eq!(
            mapping,
            json!([
                {"targetIndex":0,"screen":"inner"},{"targetIndex":1,"screen":"outer"},
                {"targetIndex":2,"screen":"inner"},{"targetIndex":3,"screen":"outer"}
            ])
        );
        let many: Vec<_> = (0..129)
            .map(|index| {
                let mut target = targets[0].clone();
                target.page = format!("page-{index}");
                target
            })
            .collect();
        assert_eq!(
            expand_targets(Platform::Ios, &many[..128]).unwrap().len(),
            256
        );
        assert_eq!(
            expand_targets(Platform::Ios, &many).unwrap_err().status,
            422
        );
        for (platform, device) in [
            (Platform::Ios, "phone"),
            (Platform::Ios, "tablet"),
            (Platform::Android, "foldable"),
        ] {
            let mut target = targets[0].clone();
            target.device = device.into();
            target.screen = Some("ignored-for-other-devices".into());
            let expanded = expand_targets(platform, &[target.clone()]).unwrap();
            assert_eq!(
                expanded,
                vec![serde_json::to_value(target.node_target()).unwrap()]
            );
            let (_, prompt) =
                node_targets(Some(&json!(expanded).to_string()), "unchanged".into()).unwrap();
            assert_eq!(prompt, "unchanged");
        }
    }

    #[test]
    fn duo_selects_requested_screen_and_limits_actual_image_count() {
        let targets: Vec<ScreenshotTargetInput> = serde_json::from_value(json!([
            {"locale":"en","page":"home","device":"foldable","screen":"outer"},
            {"locale":"ja","page":"home","device":"foldable","screen":"inner"},
            {"locale":"en","page":"details","device":"foldable"}
        ]))
        .unwrap();
        let expanded = expand_targets(Platform::Ios, &targets).unwrap();
        assert_eq!(
            expanded
                .iter()
                .map(|v| v["screen"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["outer", "inner", "inner", "outer"]
        );
        let mut invalid = targets[0].clone();
        invalid.screen = Some("both".into());
        assert_eq!(
            expand_targets(Platform::Ios, &[invalid])
                .unwrap_err()
                .status,
            422
        );
        let mut many: Vec<_> = (0..256)
            .map(|i| {
                let mut target = targets[0].clone();
                target.page = format!("page{i}");
                target
            })
            .collect();
        assert_eq!(expand_targets(Platform::Ios, &many).unwrap().len(), 256);
        many[0].screen = None;
        assert_eq!(
            expand_targets(Platform::Ios, &many).unwrap_err().status,
            422
        );
        let null: Vec<ScreenshotTargetInput> = serde_json::from_value(
            json!([{"locale":"en","page":"home","device":"foldable","screen":null}]),
        )
        .unwrap();
        assert_eq!(expand_targets(Platform::Ios, &null).unwrap().len(), 2);
    }

    #[test]
    fn duo_jobs_upload_both_screens_independently_and_callback_with_screen() {
        for review in [false, true] {
            let (registry, node, old, old_lease, _) = ticket_fixture();
            registry
                .finish_screenshot(&node, &old, &old_lease, Err("capture_failed"), "running")
                .unwrap();
            let integration = registry
                .issue_integration(serde_json::from_value(json!({"name":"Duo fixture"})).unwrap())
                .unwrap();
            let targets = serde_json::from_value::<Vec<ScreenshotTargetInput>>(json!([
                {"locale":"en","page":"home","device":"foldable"}
            ]))
            .unwrap();
            let job = registry
                .enqueue_screenshot_v2(
                    &integration,
                    Platform::Ios,
                    "com.example.fixture",
                    "",
                    "capture",
                    &targets,
                )
                .unwrap();
            let id = job["jobId"].as_str().unwrap();
            let claimed = registry
                .claim_screenshot_with_protocols(&node, true, false, true, review)
                .unwrap()
                .unwrap();
            assert_eq!(claimed["target"].as_array().unwrap().len(), 2);
            assert_eq!(claimed["executionTimeoutSeconds"], (30 + 2 * 15) * 60);
            let lease = claimed["lease"].as_str().unwrap();
            let fp = oss_fingerprint(&registry.screenshot_settings().unwrap().oss).unwrap();
            for (index, screen) in ["inner", "outer"].iter().enumerate() {
                registry
                    .prepare_target_ticket(
                        &node,
                        id,
                        lease,
                        index,
                        64,
                        &"a".repeat(64),
                        &"b".repeat(32),
                        &fp,
                        &format!("materials/{index}.png"),
                    )
                    .unwrap();
                let key = format!("materials/{index}.png");
                let result = registry.complete_target_ticket_for_object(&node,id,lease,index,&fp,&json!({"imageUrl":format!("https://images.example/{index}.png"),"sha256":format!("sha-{index}")}),Some(&key)).unwrap();
                assert_eq!(result["delivered"], index == 1 && !review);
                assert_eq!(
                    result["result"]["images"][index]["target"]["screen"],
                    *screen
                );
                if review && index == 0 {
                    assert_eq!(
                        registry
                            .finish_reviewed_screenshot(&node, id, lease)
                            .unwrap_err()
                            .code,
                        "screenshot_targets_incomplete"
                    );
                }
            }
            if review {
                let discarded = registry
                    .discard_screenshot_target(&node, id, lease, 1, "materials/1.png")
                    .unwrap();
                assert_eq!(discarded["result"]["images"].as_array().unwrap().len(), 1);
                assert_eq!(
                    discarded["result"]["images"][0]["target"]["screen"],
                    "inner"
                );
                assert_eq!(
                    registry
                        .finish_reviewed_screenshot(&node, id, lease)
                        .unwrap_err()
                        .code,
                    "screenshot_targets_incomplete"
                );
                registry
                    .prepare_target_ticket(
                        &node,
                        id,
                        lease,
                        1,
                        64,
                        &"a".repeat(64),
                        &"b".repeat(32),
                        &fp,
                        "materials/retake.png",
                    )
                    .unwrap();
                registry
                    .complete_target_ticket_for_object(
                        &node,
                        id,
                        lease,
                        1,
                        &fp,
                        &json!({"imageUrl":"https://images.example/1.png","sha256":"sha-1"}),
                        Some("materials/retake.png"),
                    )
                    .unwrap();
                assert_eq!(
                    registry
                        .finish_reviewed_screenshot(&node, id, lease)
                        .unwrap()["delivered"],
                    true
                );
            }
            let status = registry.screenshot_status(&integration, id).unwrap();
            assert_eq!(status["status"], "succeeded");
            assert_eq!(status["target"][0]["screen"], "inner");
            assert_eq!(status["target"][1]["screen"], "outer");
            let body: String = registry
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT body FROM screenshot_notifications WHERE job_id=?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
            let body: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(body["status"], "done");
            assert_eq!(
                body["items"],
                json!([
                    {"slot":"home","language":"en","screen":"inner","url":"https://images.example/0.png","version":"sha-0"},
                    {"slot":"home","language":"en","screen":"outer","url":"https://images.example/1.png","version":"sha-1"}
                ])
            );
        }
    }

    #[test]
    fn structured_jobs_preserve_identity_targets_and_partial_results() {
        let (registry, node, old, old_lease, integration_id) = ticket_fixture();
        registry
            .finish_screenshot(&node, &old, &old_lease, Err("capture_failed"), "running")
            .unwrap();
        let integration = registry
            .issue_integration(serde_json::from_value(json!({"name":"V2 fixture"})).unwrap())
            .unwrap();
        let targets: Vec<ScreenshotTargetInput> = serde_json::from_value(json!([
            {"locale":"en-US","page":"home","device":"phone"},
            {"locale":"zh-CN","page":"settings","device":"phone"}
        ]))
        .unwrap();
        let prompt = "  exact prompt\n";
        let job = registry
            .enqueue_screenshot_v2(
                &integration,
                Platform::Ios,
                "com.example.fixture",
                "",
                prompt,
                &targets,
            )
            .unwrap();
        let id = job["jobId"].as_str().unwrap();
        assert!(Uuid::parse_str(id).is_ok());
        assert_eq!(
            registry.claim_screenshot(&node).unwrap_err().code,
            "screenshot_connector_upgrade_required"
        );
        assert_eq!(
            registry.screenshot_status(&integration, id).unwrap()["status"],
            "queued"
        );
        assert!(job.get("taskId").is_none());
        let claimed = registry
            .claim_screenshot_with_timing_protocol(&node, true, false, true)
            .unwrap()
            .unwrap();
        assert_eq!(claimed["prompt"], prompt);
        assert_eq!(claimed["target"], serde_json::to_value(&targets).unwrap());
        assert_eq!(claimed["jobId"], id);
        let lease = claimed["lease"].as_str().unwrap();
        let deadline: i64 = registry
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT deadline FROM screenshot_jobs WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let fp = oss_fingerprint(&registry.screenshot_settings().unwrap().oss).unwrap();
        for index in 0..2 {
            registry
                .prepare_target_ticket(
                    &node,
                    id,
                    lease,
                    index,
                    64,
                    &"a".repeat(64),
                    &"b".repeat(32),
                    &fp,
                    &format!("screenshots/{index}.png"),
                )
                .unwrap();
            if index == 0 {
                assert_eq!(
                    registry
                        .prepare_target_ticket(
                            &node,
                            id,
                            lease,
                            1,
                            64,
                            &"a".repeat(64),
                            &"b".repeat(32),
                            &fp,
                            "screenshots/other.png"
                        )
                        .unwrap_err()
                        .code,
                    "screenshot_target_pending"
                );
            }
            let result = registry
                .complete_target_ticket(
                    &node,
                    id,
                    lease,
                    index,
                    &fp,
                    &json!({"imageUrl":"https://cdn.example/fixture.png"}),
                )
                .unwrap();
            assert_eq!(result["delivered"], index == 1);
            assert_eq!(
                result["result"]["images"].as_array().unwrap().len(),
                index + 1
            );
            let repeated = registry
                .complete_target_ticket(&node, id, lease, index, &fp, &json!({}))
                .unwrap();
            assert_eq!(repeated, result);
            assert_eq!(
                registry
                    .db
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT deadline FROM screenshot_jobs WHERE id=?1",
                        [id],
                        |r| r.get::<_, i64>(0)
                    )
                    .unwrap(),
                deadline
            );
        }
        assert_eq!(
            registry.screenshot_status(&integration, id).unwrap()["status"],
            "succeeded"
        );
        registry
            .db
            .lock()
            .unwrap()
            .execute("UPDATE screenshot_jobs SET deadline=0 WHERE id=?1", [id])
            .unwrap();
        assert_eq!(
            registry
                .target_ticket(&node, id, lease, 0)
                .unwrap_err()
                .code,
            "invalid_job_lease"
        );
        assert!(!integration_id.is_empty());
    }

    fn ticket_fixture() -> (Registry, String, String, String, String) {
        let registry = Registry::open(
            ":memory:",
            "direct-delivery-registry-fixture-key-0123456789",
        )
        .unwrap();
        let node = registry
            .create_with_kind(
                ConnectorInput {
                    name: "Fixture screenshot node".into(),
                },
                ConnectorKind::Screenshot,
            )
            .unwrap();
        let integration = registry
            .issue_integration(
                serde_json::from_value(json!({"name":"Fixture screenshots"})).unwrap(),
            )
            .unwrap();
        verified_app(&registry, "com.example.fixture");
        registry
            .bind_screenshot(Platform::Ios, "com.example.fixture", &node.connector_id)
            .unwrap();
        let queued = registry
            .enqueue_screenshot(
                &integration,
                Platform::Ios,
                "com.example.fixture",
                "",
                "Fixture prompt",
            )
            .unwrap();
        let job = queued["jobId"].as_str().unwrap().to_owned();
        let claimed = registry
            .claim_screenshot(&node.connector_id)
            .unwrap()
            .unwrap();
        let lease = claimed["lease"].as_str().unwrap().to_owned();
        let fingerprint = oss_fingerprint(&registry.screenshot_settings().unwrap().oss).unwrap();
        registry
            .prepare_screenshot_ticket(
                &node.connector_id,
                &job,
                &lease,
                64,
                &"a".repeat(64),
                &"b".repeat(32),
                &fingerprint,
                "screenshots/fixture.png",
            )
            .unwrap();
        (registry, node.connector_id, job, lease, integration.id)
    }

    #[test]
    fn screenshot_upgrade_blocks_new_claims_but_keeps_the_running_lease_valid() {
        let (registry, node, job, lease, integration) = ticket_fixture();
        let access = registry
            .authenticate_integration(&registry.integration_token(&integration).unwrap())
            .unwrap();
        registry
            .enqueue_screenshot(
                &access,
                Platform::Ios,
                "com.example.fixture",
                "",
                "Next fixture",
            )
            .unwrap();
        let snapshot = crate::store_upgrades::UpgradeNode {
            connector_id: node.clone(),
            name: "fixture".into(),
            request_id: None,
            version: Some("1.0.0".into()),
            target: Some("darwin-arm64".into()),
            state: "notified".into(),
            reason: None,
            error_code: None,
            updated_at: store_update::now(),
            command: None,
        };
        let batch = registry
            .create_node_upgrade_batch(
                ConnectorKind::Screenshot,
                "9.0.0",
                vec![snapshot],
                vec![("darwin-arm64".into(), b"fixture".to_vec())],
            )
            .unwrap();
        assert!(registry.claim_screenshot(&node).unwrap().is_none());
        assert!(!registry.screenshot_upgrade_idle(&node).unwrap());
        registry
            .finish_screenshot(&node, &job, &lease, Ok(&json!({"fixture":true})), "running")
            .unwrap();
        assert!(registry.screenshot_upgrade_idle(&node).unwrap());
        assert!(registry.claim_screenshot(&node).unwrap().is_none());
        registry
            .upgrade_status(
                &node,
                &crate::store_upgrades::UpgradeStatus {
                    request_id: batch.nodes[0].request_id.clone().unwrap(),
                    node_id: node.clone(),
                    state: "failed".into(),
                    error_code: Some("fixture_failure".into()),
                },
            )
            .unwrap();
        assert!(registry.claim_screenshot(&node).unwrap().is_some());
    }

    #[test]
    fn completion_transaction_rejects_oss_changes_but_accepts_notification_only_changes() {
        let (registry, node, job, lease, _) = ticket_fixture();
        let fingerprint = registry
            .screenshot_ticket(&node, &job, &lease)
            .unwrap()
            .config_fingerprint;
        registry
            .save_screenshot_settings(
                &serde_json::from_value(
                    json!({"notification":{"url":"https://notify.fixture.example"}}),
                )
                .unwrap(),
            )
            .unwrap();
        assert_eq!(
            oss_fingerprint(&registry.screenshot_settings().unwrap().oss).unwrap(),
            fingerprint
        );
        registry
            .save_screenshot_settings(
                &serde_json::from_value(json!({"oss":{"prefix":"changed"}})).unwrap(),
            )
            .unwrap();
        assert_eq!(
            registry
                .complete_screenshot_ticket(
                    &node,
                    &job,
                    &lease,
                    &fingerprint,
                    &json!({"imageUrl":"https://cdn.fixture.example/fixture.png"})
                )
                .unwrap_err()
                .code,
            "screenshot_oss_config_changed"
        );
        assert!(registry
            .screenshot_ticket(&node, &job, &lease)
            .unwrap()
            .result
            .is_none());
    }

    #[test]
    fn expired_lease_revoked_integration_or_disabled_node_cannot_complete() {
        for invalidation in ["expired", "revoked", "disabled"] {
            let (registry, node, job, lease, integration) = ticket_fixture();
            let fingerprint = registry
                .screenshot_ticket(&node, &job, &lease)
                .unwrap()
                .config_fingerprint;
            match invalidation {
                "expired" => {
                    registry
                        .db
                        .lock()
                        .unwrap()
                        .execute("UPDATE screenshot_jobs SET deadline=0 WHERE id=?1", [&job])
                        .unwrap();
                }
                "revoked" => registry.revoke_integration(&integration).unwrap(),
                _ => {
                    registry.set_enabled(&node, false).unwrap();
                }
            }
            assert!(registry.screenshot_ticket(&node, &job, &lease).is_err());
            assert_eq!(
                registry
                    .complete_screenshot_ticket(
                        &node,
                        &job,
                        &lease,
                        &fingerprint,
                        &json!({"imageUrl":"https://cdn.fixture.example/fixture.png"})
                    )
                    .unwrap_err()
                    .code,
                "invalid_job_lease"
            );
        }
    }
}
