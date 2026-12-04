//! Durable administrator sessions. Only credential digests are persisted.
use super::{database_error, Registry, Result};
use hmac::{Hmac, Mac};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use sha2::Sha256;
use std::time::{SystemTime, UNIX_EPOCH};
use store_protocol::StoreError;
use uuid::Uuid;

pub(crate) const LIFETIME_SECONDS: i64 = 7 * 24 * 60 * 60;

pub(super) fn create_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS setup_sessions (
        id_hash TEXT PRIMARY KEY, admin_hash TEXT NOT NULL, expires_at INTEGER NOT NULL);",
    )
    .map_err(database_error)
}

fn now() -> Result<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs() as i64)
        .map_err(|_| StoreError::new(500, "session_clock_error", "Session clock unavailable"))
}

impl Registry {
    pub(crate) fn setup_cache_scope(&self, admin: &str) -> String {
        self.setup_digest(b"setup-ui-cache\0", admin.as_bytes())
    }

    fn setup_digest(&self, domain: &[u8], value: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.signing_key).expect("HMAC key");
        mac.update(domain);
        mac.update(value);
        hex::encode(mac.finalize().into_bytes())
    }

    pub(crate) fn create_setup_session(&self, admin: &str, previous: Option<Uuid>) -> Result<Uuid> {
        let now = now()?;
        let scope = self.setup_digest(b"setup-admin\0", admin.as_bytes());
        let id = Uuid::new_v4();
        let hash = self.setup_digest(b"setup-cookie\0", id.as_bytes());
        let mut db = self.db.lock().unwrap();
        let transaction = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        transaction
            .execute(
                "DELETE FROM setup_sessions WHERE expires_at<=?1 OR admin_hash!=?2",
                params![now, scope],
            )
            .map_err(database_error)?;
        if let Some(previous) = previous {
            transaction
                .execute(
                    "DELETE FROM setup_sessions WHERE id_hash=?1",
                    [self.setup_digest(b"setup-cookie\0", previous.as_bytes())],
                )
                .map_err(database_error)?;
        }
        let count: i64 = transaction
            .query_row("SELECT COUNT(*) FROM setup_sessions", [], |row| row.get(0))
            .map_err(database_error)?;
        if count >= 128 {
            return Err(StoreError::new(
                503,
                "setup_sessions_full",
                "Administrator session limit reached",
            ));
        }
        transaction
            .execute(
                "INSERT INTO setup_sessions(id_hash,admin_hash,expires_at) VALUES(?1,?2,?3)",
                params![hash, scope, now + LIFETIME_SECONDS],
            )
            .map_err(database_error)?;
        transaction.commit().map_err(database_error)?;
        Ok(id)
    }

    pub(crate) fn valid_setup_session(&self, id: Uuid, admin: &str) -> Result<bool> {
        let hash = self.setup_digest(b"setup-cookie\0", id.as_bytes());
        let scope = self.setup_digest(b"setup-admin\0", admin.as_bytes());
        self.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT 1 FROM setup_sessions WHERE id_hash=?1 AND admin_hash=?2 AND expires_at>?3",
                params![hash, scope, now()?],
                |_| Ok(()),
            )
            .optional()
            .map(|row| row.is_some())
            .map_err(database_error)
    }

    pub(crate) fn revoke_setup_session(&self, id: Uuid) -> Result<()> {
        self.db
            .lock()
            .unwrap()
            .execute(
                "DELETE FROM setup_sessions WHERE id_hash=?1",
                [self.setup_digest(b"setup-cookie\0", id.as_bytes())],
            )
            .map_err(database_error)?;
        Ok(())
    }

    pub(crate) fn renew_setup_session(&self, id: Uuid, admin: &str) -> Result<bool> {
        self.renew_setup_session_at(id, admin, now()?)
    }

    fn renew_setup_session_at(&self, id: Uuid, admin: &str, now: i64) -> Result<bool> {
        let hash = self.setup_digest(b"setup-cookie\0", id.as_bytes());
        let scope = self.setup_digest(b"setup-admin\0", admin.as_bytes());
        // One conditional write: logout/expiry/Token changes cannot be revived.
        self.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE setup_sessions SET expires_at=?1
                 WHERE id_hash=?2 AND admin_hash=?3 AND expires_at>?4",
                params![now + LIFETIME_SECONDS, hash, scope, now],
            )
            .map(|changed| changed == 1)
            .map_err(database_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_cache_scope_survives_reopening_and_changes_with_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("registry.sqlite3");
        let signing = "test-signing-key-01234567890123456789";
        let admin = "a".repeat(64);
        let registry = Registry::open(&path, signing).unwrap();
        let scope = registry.setup_cache_scope(&admin);
        assert_eq!(scope.len(), 64);
        assert_ne!(scope, admin);
        assert_ne!(scope, registry.setup_cache_scope("changed-admin"));
        drop(registry);
        assert_eq!(
            Registry::open(&path, signing)
                .unwrap()
                .setup_cache_scope(&admin),
            scope
        );
        assert_ne!(
            Registry::open(&path, "another-signing-key-01234567890123456789")
                .unwrap()
                .setup_cache_scope(&admin),
            scope
        );
    }

    #[test]
    fn reads_do_not_renew_and_activity_only_extends_live_matching_sessions() {
        let registry = Registry::open(":memory:", "test-signing-key-01234567890123456789").unwrap();
        let id = registry
            .create_setup_session("administrator-test", None)
            .unwrap();
        let hash = registry.setup_digest(b"setup-cookie\0", id.as_bytes());
        let expiry = || {
            registry
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT expires_at FROM setup_sessions WHERE id_hash=?1",
                    [&hash],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap()
        };
        let initial = expiry();
        assert!(initial >= now().unwrap() + 604799);
        assert!(registry
            .valid_setup_session(id, "administrator-test")
            .unwrap());
        assert_eq!(expiry(), initial);
        assert!(!registry
            .renew_setup_session_at(id, "wrong-admin", initial - 1)
            .unwrap());
        assert_eq!(expiry(), initial);
        assert!(registry
            .renew_setup_session_at(id, "administrator-test", initial - 1)
            .unwrap());
        let extended = initial - 1 + 604800;
        assert_eq!(expiry(), extended);
        assert!(!registry
            .renew_setup_session_at(id, "administrator-test", extended)
            .unwrap());
        assert_eq!(expiry(), extended);
        registry.revoke_setup_session(id).unwrap();
        assert!(!registry
            .renew_setup_session_at(id, "administrator-test", initial)
            .unwrap());
    }

    #[test]
    fn setup_sessions_are_bounded_hashed_and_rotate_without_locking_out_login() {
        let registry = Registry::open(":memory:", "test-signing-key-01234567890123456789").unwrap();
        let mut ids = Vec::new();
        for _ in 0..128 {
            ids.push(
                registry
                    .create_setup_session("administrator-test", None)
                    .unwrap(),
            );
        }
        assert_eq!(
            registry
                .create_setup_session("administrator-test", None)
                .unwrap_err()
                .code,
            "setup_sessions_full"
        );
        let replacement = registry
            .create_setup_session("administrator-test", Some(ids[0]))
            .unwrap();
        assert!(!registry
            .valid_setup_session(ids[0], "administrator-test")
            .unwrap());
        assert!(registry
            .valid_setup_session(replacement, "administrator-test")
            .unwrap());
        let stored: (String, String) = registry
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT id_hash,admin_hash FROM setup_sessions LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(stored.0.len(), 64);
        assert_eq!(stored.1.len(), 64);
        assert!(!ids.iter().any(|id| id.to_string() == stored.0));
        assert!(!registry
            .valid_setup_session(replacement, "changed-admin")
            .unwrap());
        let changed = registry
            .create_setup_session("changed-admin", None)
            .unwrap();
        assert!(registry
            .valid_setup_session(changed, "changed-admin")
            .unwrap());
        let count: i64 = registry
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM setup_sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }
}
