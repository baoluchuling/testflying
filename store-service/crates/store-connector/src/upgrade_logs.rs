//! Read existing Windows upgrade-manager logs through the installed worker.
use super::*;
use serde_json::Value;
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};
use store_protocol::logs::MAX_LOG_CHUNK;
use store_provider::upgrade_logs::{upgrade_log_hour, UpgradeLogRequest, MAX_UPGRADE_LOG_BYTES};

const RETENTION_HOURS: u64 = 7 * 24;
type LogResult<T> = Result<T, StoreError>;

fn unavailable() -> StoreError {
    StoreError::new(
        503,
        "upgrade_logs_unavailable",
        "Upgrade manager log is unavailable",
    )
}

fn file_error(error: io::Error) -> StoreError {
    if error.kind() == io::ErrorKind::NotFound {
        StoreError::new(
            404,
            "upgrade_logs_not_found",
            "No upgrade manager log for this hour",
        )
    } else {
        unavailable()
    }
}

fn invalid() -> StoreError {
    StoreError::new(422, "invalid_log_request", "Invalid upgrade log request")
}

fn limit() -> StoreError {
    StoreError::new(
        413,
        "upgrade_log_too_large",
        "Upgrade manager log exceeds the size limit",
    )
}

fn is_plain(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}

fn check_directories(private: &Path) -> LogResult<()> {
    // The path comes from the validated installed updater state, never a request.
    for path in private.ancestors().take(3) {
        let meta = fs::symlink_metadata(path).map_err(file_error)?;
        if !meta.is_dir() || !is_plain(&meta) {
            return Err(unavailable());
        }
    }
    Ok(())
}

fn open_log(private: &Path, hour: u64) -> LogResult<(File, u64)> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(private.join(format!("upgrade-{hour:010}.jsonl")))
        .map_err(file_error)?;
    let meta = file.metadata().map_err(file_error)?;
    if !meta.is_file() || !is_plain(&meta) {
        return Err(unavailable());
    }
    Ok((file, meta.len()))
}

fn retained(hour: u64, now: u64) -> bool {
    hour <= now && hour.saturating_add(RETENTION_HOURS) > now
}

fn latest_hour(private: &Path, now: u64) -> LogResult<u64> {
    let mut latest = None;
    for item in fs::read_dir(private).map_err(file_error)? {
        let item = item.map_err(file_error)?;
        if let Some(hour) = item.file_name().to_str().and_then(upgrade_log_hour) {
            if retained(hour, now) && latest.is_none_or(|old| hour > old) {
                latest = Some(hour);
            }
        }
    }
    latest.ok_or_else(|| file_error(io::ErrorKind::NotFound.into()))
}

fn execute(private: &Path, request: UpgradeLogRequest, now: u64) -> LogResult<Value> {
    if request.request_id.is_empty() || request.request_id.len() > 128 {
        return Err(invalid());
    }
    check_directories(private)?;
    match request.upgrade_log {
        LogAction::Latest => {
            let hour = match request.hour {
                Some(hour) if retained(hour, now) => hour,
                Some(_) => return Err(file_error(io::ErrorKind::NotFound.into())),
                None => latest_hour(private, now)?,
            };
            let (_, size) = open_log(private, hour)?;
            if size > MAX_UPGRADE_LOG_BYTES {
                return Err(limit());
            }
            Ok(json!({"file":format!("upgrade-{hour:010}.jsonl"),"sizeBytes":size}))
        }
        LogAction::Read {
            file,
            offset,
            length,
            snapshot_size,
        } => {
            let hour = upgrade_log_hour(&file).ok_or_else(invalid)?;
            if request.hour.is_some()
                || length == 0
                || length as usize > MAX_LOG_CHUNK
                || offset > snapshot_size
            {
                return Err(invalid());
            }
            if !retained(hour, now) {
                return Err(file_error(io::ErrorKind::NotFound.into()));
            }
            if snapshot_size > MAX_UPGRADE_LOG_BYTES {
                return Err(limit());
            }
            let (mut handle, size) = open_log(private, hour)?;
            if size < snapshot_size {
                return Err(unavailable());
            }
            handle.seek(SeekFrom::Start(offset)).map_err(file_error)?;
            let mut bytes = vec![0; (snapshot_size - offset).min(length as u64) as usize];
            handle.read_exact(&mut bytes).map_err(file_error)?;
            Ok(
                json!({"file":file,"offset":offset,"snapshotSize":snapshot_size,"data":upload::encode_chunk(&bytes)}),
            )
        }
    }
}

impl Executor {
    pub(crate) fn upgrade_logs_supported(&self) -> bool {
        self.upgrade.log_directory().is_some()
    }

    pub(crate) async fn execute_upgrade_log(&self, request: UpgradeLogRequest) -> StoreReply {
        let id = request.request_id.clone();
        let result = match self.upgrade.log_directory() {
            Some(private) => tokio::task::spawn_blocking(move || {
                execute(&private, request, store_update::now() / 3600)
            })
            .await
            .unwrap_or_else(|_| Err(unavailable())),
            None => Err(unavailable()),
        };
        StoreReply::from_result(id, result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retrieves_exact_retained_hour_and_keeps_snapshot_length() {
        let root = tempfile::tempdir().unwrap();
        let private = root.path().join("updater/private");
        fs::create_dir_all(&private).unwrap();
        fs::write(private.join("upgrade-0000000199.jsonl"), b"old\n").unwrap();
        let latest = private.join("upgrade-0000000200.jsonl");
        fs::write(&latest, b"failed\n").unwrap();
        fs::write(private.join("upgrade-0000000201.jsonl"), b"future\n").unwrap();
        fs::write(private.join("transaction.json"), b"private").unwrap();
        let request = |hour, upgrade_log| UpgradeLogRequest {
            request_id: "id".into(),
            upgrade_log,
            hour,
        };

        let snap = execute(&private, request(None, LogAction::Latest), 200).unwrap();
        assert_eq!(snap["file"], "upgrade-0000000200.jsonl");
        assert_eq!(snap["sizeBytes"], 7);
        let prior = execute(&private, request(Some(199), LogAction::Latest), 200).unwrap();
        assert_eq!(prior["file"], "upgrade-0000000199.jsonl");
        assert_eq!(
            execute(&private, request(Some(32), LogAction::Latest), 200)
                .unwrap_err()
                .status,
            404
        );
        fs::write(&latest, b"failed\nlater\n").unwrap();
        let bytes = execute(
            &private,
            request(
                None,
                LogAction::Read {
                    file: "upgrade-0000000200.jsonl".into(),
                    offset: 0,
                    length: 400,
                    snapshot_size: 7,
                },
            ),
            200,
        )
        .unwrap();
        assert_eq!(
            upload::decode_chunk(bytes["data"].as_str().unwrap()).unwrap(),
            b"failed\n"
        );

        let error = execute(
            &private,
            request(
                None,
                LogAction::Read {
                    file: "transaction.json".into(),
                    offset: 0,
                    length: 1,
                    snapshot_size: 1,
                },
            ),
            200,
        )
        .unwrap_err();
        assert_eq!(error.code, "invalid_log_request");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                private.join("transaction.json"),
                private.join("upgrade-0000000198.jsonl"),
            )
            .unwrap();
            assert!(execute(&private, request(Some(198), LogAction::Latest), 200).is_err());
        }
    }
}
