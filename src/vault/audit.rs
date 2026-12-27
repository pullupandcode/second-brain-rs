//! Append-only write provenance and recoverable lifecycle records.
#![allow(clippy::significant_drop_tightening)]
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::{Value, json};

/// Persistence failures; filesystem details are never exposed to clients.
#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    /// Database operation failed.
    #[error("audit database error")]
    Database(#[from] rusqlite::Error),
    /// Filesystem operation failed.
    #[error("audit filesystem error")]
    Io(#[from] std::io::Error),
    /// Background task failed.
    #[error("audit task error")]
    Join(#[from] tokio::task::JoinError),
}
/// The authenticated principal on whose behalf a mutation is performed.
///
/// Recorded in every durable audit row so provenance answers "who", not only
/// "what". Construct from an [`AuthContext`](crate::auth::AuthContext) for
/// request-driven writes, or with [`WriteActor::new`] for tests and tooling.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct WriteActor {
    /// Canonical subject identity.
    pub subject: String,
    /// Token issuer, when authenticated by a token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// OAuth client id, when present in the token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// Token identifier (`jti`), when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
}
impl WriteActor {
    /// An actor known only by subject.
    #[must_use]
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            issuer: None,
            client_id: None,
            token_id: None,
        }
    }
    /// Attach the token issuer.
    #[must_use]
    pub fn with_issuer(mut self, issuer: impl Into<String>) -> Self {
        self.issuer = Some(issuer.into());
        self
    }
    /// Attach the OAuth client id.
    #[must_use]
    pub fn with_client_id(mut self, client_id: impl Into<String>) -> Self {
        self.client_id = Some(client_id.into());
        self
    }
    /// Attach the token identifier.
    #[must_use]
    pub fn with_token_id(mut self, token_id: impl Into<String>) -> Self {
        self.token_id = Some(token_id.into());
        self
    }
}
impl From<&crate::auth::AuthContext> for WriteActor {
    fn from(auth: &crate::auth::AuthContext) -> Self {
        Self {
            subject: auth.subject.clone(),
            issuer: Some(auth.issuer.clone()),
            client_id: auth.client_id.clone(),
            token_id: auth.token_id.clone(),
        }
    }
}
/// Provenance for a write attempt. Note content is deliberately excluded.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditInput {
    /// Primitive operation name.
    pub operation: String,
    /// Vault-relative target.
    pub path: String,
    /// Expected old content hash.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_sha256: Option<String>,
    /// Non-content operation metadata.
    pub metadata: Value,
    /// Who requested the mutation.
    pub actor: WriteActor,
}
const ACTOR_COLUMNS: [&str; 4] = ["subject", "issuer", "client_id", "token_id"];
/// Add actor columns to databases created before they existed. Additive only.
fn ensure_actor_columns(db: &Connection) -> Result<(), rusqlite::Error> {
    for table in ["write_audit", "write_audit_attempts"] {
        let mut stmt = db.prepare(&format!("PRAGMA table_info({table})"))?;
        let existing = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<Vec<_>, _>>()?;
        for column in ACTOR_COLUMNS {
            if !existing.iter().any(|name| name == column) {
                db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))?;
            }
        }
    }
    Ok(())
}
fn actor_fields(
    map: &mut serde_json::Map<String, Value>,
    row: &rusqlite::Row<'_>,
    first: usize,
) -> rusqlite::Result<()> {
    for (offset, key) in ["subject", "issuer", "clientId", "tokenId"]
        .iter()
        .enumerate()
    {
        if let Some(value) = row.get::<_, Option<String>>(first + offset)? {
            map.insert((*key).to_owned(), json!(value));
        }
    }
    Ok(())
}
/// SQLite-backed append-only audit store. Use from blocking worker threads.
#[derive(Debug)]
pub struct VaultWriteAuditStore {
    db: Mutex<Connection>,
}
impl VaultWriteAuditStore {
    /// Open or initialize a durable audit database.
    /// # Errors
    /// Returns an error if SQLite cannot open or initialize the database.
    pub fn open(path: &Path) -> Result<Self, AuditError> {
        if path != Path::new(":memory:") {
            super::private::private_file(path)?;
        }
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;
CREATE TABLE IF NOT EXISTS write_audit(id INTEGER PRIMARY KEY AUTOINCREMENT,operation TEXT NOT NULL CHECK(operation IN ('create_note','replace_note','update_frontmatter','replace_section_by_marker','delete_note','hard_delete_note')),path TEXT NOT NULL,base_sha256 TEXT,result_sha256 TEXT NOT NULL,metadata_json TEXT NOT NULL DEFAULT '{}',created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')));
CREATE TABLE IF NOT EXISTS write_audit_attempts(id INTEGER PRIMARY KEY AUTOINCREMENT,attempt_id TEXT NOT NULL,event_type TEXT NOT NULL CHECK(event_type IN ('started','succeeded','failed')),operation TEXT CHECK(operation IN ('create_note','replace_note','update_frontmatter','replace_section_by_marker','delete_note','hard_delete_note')),path TEXT,base_sha256 TEXT,result_sha256 TEXT,error_message TEXT,metadata_json TEXT NOT NULL DEFAULT '{}',created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),CHECK((event_type='started' AND operation IS NOT NULL AND path IS NOT NULL) OR (event_type='succeeded' AND result_sha256 IS NOT NULL) OR (event_type='failed' AND error_message IS NOT NULL)));
CREATE INDEX IF NOT EXISTS write_audit_attempts_attempt_id_idx ON write_audit_attempts(attempt_id);
CREATE TABLE IF NOT EXISTS metadata_audit(id INTEGER PRIMARY KEY AUTOINCREMENT,operation TEXT NOT NULL,path TEXT NOT NULL,result_sha256 TEXT NOT NULL,subject TEXT NOT NULL,issuer TEXT,client_id TEXT,token_id TEXT,metadata_json TEXT NOT NULL DEFAULT '{}',created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')));")?;
        ensure_actor_columns(&db)?;
        for table in ["write_audit", "write_audit_attempts", "metadata_audit"] {
            for event in ["UPDATE", "DELETE"] {
                db.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS {table}_no_{event} BEFORE {event} ON {table} BEGIN SELECT RAISE(ABORT,'{table} is append-only'); END;"))?;
            }
            db.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS {table}_no_existing_id_insert BEFORE INSERT ON {table} WHEN NEW.id IS NOT NULL AND EXISTS(SELECT 1 FROM {table} WHERE id=NEW.id) BEGIN SELECT RAISE(ABORT,'{table} is append-only'); END;"))?;
        }
        // SQLite silently opens a read-only file; BEGIN IMMEDIATE still succeeds
        // there. Writing the schema version marker is a real write, so a
        // read-only store fails at startup rather than at the first mutation.
        db.execute_batch("PRAGMA user_version = 1;")?;
        Ok(Self { db: Mutex::new(db) })
    }
    /// Confirm the store can still take a write, for callers that must fail closed
    /// before publishing something they would otherwise record after the fact.
    /// # Errors
    /// Returns a database error when the store is read-only or unreachable.
    pub fn probe_writable(&self) -> Result<(), AuditError> {
        self.db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .execute_batch("PRAGMA user_version = 1;")?;
        Ok(())
    }
    /// Persist provenance for a framework metadata file published outside the note writer.
    /// # Errors
    /// Returns a database error on persistence failure.
    pub fn record_metadata_write(
        &self,
        actor: &WriteActor,
        operation: &str,
        path: &str,
        result_sha256: &str,
        metadata: &Value,
    ) -> Result<(), AuditError> {
        self.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner).execute("INSERT INTO metadata_audit(operation,path,result_sha256,subject,issuer,client_id,token_id,metadata_json) VALUES(?,?,?,?,?,?,?,?)",params![operation,path,result_sha256,actor.subject,actor.issuer,actor.client_id,actor.token_id,metadata.to_string()])?;
        Ok(())
    }
    /// Return framework metadata writes, newest first, with a bounded limit.
    /// # Errors
    /// Returns a database error if the query fails.
    pub fn list_recent_metadata_writes(
        &self,
        limit: Option<i64>,
    ) -> Result<Vec<Value>, AuditError> {
        let db = self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stmt=db.prepare("SELECT id,operation,path,result_sha256,metadata_json,created_at,subject,issuer,client_id,token_id FROM metadata_audit ORDER BY id DESC LIMIT ?")?;
        let rows=stmt.query_map([limit.unwrap_or(100).clamp(1,1000)],|r|{let raw:String=r.get(4)?;let mut v=json!({"id":r.get::<_,i64>(0)?,"operation":r.get::<_,String>(1)?,"path":r.get::<_,String>(2)?,"resultSha256":r.get::<_,String>(3)?,"metadata":serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({})),"createdAt":r.get::<_,String>(5)?});if let Some(map)=v.as_object_mut(){actor_fields(map,r,6)?;}Ok(v)})?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }
    /// Persist a start event before a filesystem mutation.
    /// # Errors
    /// Returns a database error on persistence failure.
    pub fn record_write_started(&self, input: &AuditInput) -> Result<String, AuditError> {
        let id = unique_id();
        let db = self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        db.execute("INSERT INTO write_audit_attempts(attempt_id,event_type,operation,path,base_sha256,metadata_json,subject,issuer,client_id,token_id) VALUES(?,'started',?,?,?,?,?,?,?,?)",params![id,input.operation,input.path,input.base_sha256,input.metadata.to_string(),input.actor.subject,input.actor.issuer,input.actor.client_id,input.actor.token_id])?;
        Ok(id)
    }
    /// Persist a terminal success independently from successful-write provenance.
    /// # Errors
    /// Returns a database error on persistence failure.
    pub fn record_write_succeeded(&self, id: &str, hash: &str) -> Result<(), AuditError> {
        self.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner).execute("INSERT INTO write_audit_attempts(attempt_id,event_type,result_sha256) VALUES(?,'succeeded',?)",params![id,hash])?;
        Ok(())
    }
    /// Persist a failed attempt without creating a successful-write row.
    /// # Errors
    /// Returns a database error on persistence failure.
    pub fn record_write_failed(&self, id: &str, message: &str) -> Result<(), AuditError> {
        self.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner).execute("INSERT INTO write_audit_attempts(attempt_id,event_type,error_message) VALUES(?,'failed',?)",params![id,message])?;
        Ok(())
    }
    /// Persist hashes and metadata for a completed mutation.
    /// # Errors
    /// Returns a database error on persistence failure.
    pub fn record_write(&self, input: &AuditInput, hash: &str) -> Result<(), AuditError> {
        self.db.lock().unwrap_or_else(std::sync::PoisonError::into_inner).execute("INSERT INTO write_audit(operation,path,base_sha256,result_sha256,metadata_json,subject,issuer,client_id,token_id) VALUES(?,?,?,?,?,?,?,?,?)",params![input.operation,input.path,input.base_sha256,hash,input.metadata.to_string(),input.actor.subject,input.actor.issuer,input.actor.client_id,input.actor.token_id])?;
        Ok(())
    }
    /// Persist successful provenance and its optional terminal lifecycle event together.
    /// # Errors
    /// Returns a database error when completion cannot be persisted.
    pub fn record_write_completed(
        &self,
        input: &AuditInput,
        attempt_id: Option<&str>,
        hash: &str,
    ) -> Result<(), AuditError> {
        let mut db = self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let transaction = db.transaction()?;
        if let Some(id) = attempt_id {
            transaction.execute("INSERT INTO write_audit_attempts(attempt_id,event_type,result_sha256) VALUES(?,'succeeded',?)", params![id, hash])?;
        }
        transaction.execute("INSERT INTO write_audit(operation,path,base_sha256,result_sha256,metadata_json,subject,issuer,client_id,token_id) VALUES(?,?,?,?,?,?,?,?,?)", params![input.operation,input.path,input.base_sha256,hash,input.metadata.to_string(),input.actor.subject,input.actor.issuer,input.actor.client_id,input.actor.token_id])?;
        transaction.commit()?;
        Ok(())
    }
    /// Return incomplete lifecycle starts, newest first, with a bounded limit.
    /// # Errors
    /// Returns a database error if the query fails.
    pub fn list_incomplete_writes(&self, limit: Option<i64>) -> Result<Vec<Value>, AuditError> {
        let db = self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stmt=db.prepare("SELECT attempt_id,operation,path,base_sha256,metadata_json,created_at,subject,issuer,client_id,token_id FROM write_audit_attempts s WHERE event_type='started' AND NOT EXISTS(SELECT 1 FROM write_audit_attempts t WHERE t.attempt_id=s.attempt_id AND t.event_type IN ('succeeded','failed')) ORDER BY id DESC LIMIT ?")?;
        let rows=stmt.query_map([limit.unwrap_or(100).clamp(1,1000)],|r|{let base:Option<String>=r.get(3)?;let raw:String=r.get(4)?;let mut v=json!({"attemptId":r.get::<_,String>(0)?,"operation":r.get::<_,String>(1)?,"path":r.get::<_,String>(2)?,"metadata":serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({})),"startedAt":r.get::<_,String>(5)?});if let Some(map)=v.as_object_mut(){if let Some(base)=base{map.insert("baseSha256".into(),json!(base));}actor_fields(map,r,6)?;}Ok(v)})?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }
    /// Return successful writes, newest first, with a bounded limit.
    /// # Errors
    /// Returns a database error if the query fails.
    pub fn list_recent_writes(&self, limit: Option<i64>) -> Result<Vec<Value>, AuditError> {
        let db = self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stmt=db.prepare("SELECT id,operation,path,base_sha256,result_sha256,metadata_json,created_at,subject,issuer,client_id,token_id FROM write_audit ORDER BY id DESC LIMIT ?")?;
        let rows=stmt.query_map([limit.unwrap_or(100).clamp(1,1000)],|r|{let base:Option<String>=r.get(3)?;let raw:String=r.get(5)?;let mut v=json!({"id":r.get::<_,i64>(0)?,"operation":r.get::<_,String>(1)?,"path":r.get::<_,String>(2)?,"resultSha256":r.get::<_,String>(4)?,"metadata":serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({})),"createdAt":r.get::<_,String>(6)?});if let Some(map)=v.as_object_mut(){if let Some(base)=base{map.insert("baseSha256".into(),json!(base));}actor_fields(map,r,7)?;}Ok(v)})?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }
}
/// Rotate before opening the live store when successful rows exceed retention.
///
/// Returns the archive path when rotation occurs. Retention is a soft limit:
/// unfinished lifecycle attempts defer rotation until explicitly reconciled, so
/// recovery diagnostics remain visible in the live store. Archives remain on the
/// same filesystem as the live store. Filename collisions gain a UUID suffix.
/// # Errors
/// Returns database, filesystem, or background-task failures.
// NOT cancel-safe: rename may complete before cancellation is observed. Cancellation
// after exclusive destination reservation can leave an empty archive placeholder;
// it contains no historical records and cannot overwrite an earlier archive.
pub async fn rotate_write_audit_if_needed(
    path: &Path,
    archive: &Path,
    max_rows: u64,
) -> Result<Option<PathBuf>, AuditError> {
    if max_rows == 0 || path == Path::new(":memory:") || !tokio::fs::try_exists(path).await? {
        return Ok(None);
    }
    let owned = path.to_path_buf();
    let can_rotate = tokio::task::spawn_blocking(move || -> Result<bool, rusqlite::Error> {
        let db = Connection::open(owned)?;
        let count: i64 = db.query_row("SELECT count(*) FROM write_audit", [], |r| r.get(0)).unwrap_or(0);
        if u64::try_from(count).unwrap_or(0) <= max_rows {
            return Ok(false);
        }
        let pending: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM write_audit_attempts s WHERE s.event_type='started' AND NOT EXISTS(SELECT 1 FROM write_audit_attempts t WHERE t.attempt_id=s.attempt_id AND t.event_type IN ('succeeded','failed')))", [], |r| r.get(0))?;
        Ok(!pending)
    }).await??;
    if !can_rotate {
        return Ok(None);
    }
    tokio::fs::create_dir_all(archive).await?;
    archive_at(path, archive, time::OffsetDateTime::now_utc())
        .await
        .map(Some)
}
async fn archive_at(
    path: &Path,
    archive: &Path,
    now: time::OffsetDateTime,
) -> Result<PathBuf, AuditError> {
    let timestamp = archive_timestamp(now);
    let mut destination = archive.join(format!("write-audit.{timestamp}.sqlite"));
    loop {
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)
            .await
        {
            Ok(reservation) => {
                drop(reservation);
                super::private::private_file(&destination)?;
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                destination =
                    archive.join(format!("write-audit.{timestamp}.{}.sqlite", unique_id()));
            }
            Err(error) => return Err(error.into()),
        }
    }
    // Replace only the empty file this call exclusively reserved. Rename avoids
    // an archived hard link remaining aliased to a live database after cancellation.
    if let Err(error) = tokio::fs::rename(path, &destination).await {
        let _cleanup = tokio::fs::remove_file(&destination).await;
        return Err(error.into());
    }
    // The rename carried the live file's inode and mode over the reservation.
    super::private::private_file(&destination)?;
    Ok(destination)
}

pub(crate) fn unique_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn archive_timestamp(now: time::OffsetDateTime) -> String {
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}{:03}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.millisecond()
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod recovery_tests {
    use super::*;

    #[tokio::test]
    async fn archive_reservation_returns_noncollision_errors_promptly() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("live.sqlite");
        tokio::fs::write(&source, b"live history").await.unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            archive_at(
                &source,
                &dir.path().join("missing-directory"),
                time::OffsetDateTime::UNIX_EPOCH,
            ),
        )
        .await
        .unwrap();
        assert!(
            matches!(result, Err(AuditError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound)
        );
        assert_eq!(tokio::fs::read(&source).await.unwrap(), b"live history");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn failed_archive_rename_cleans_up_only_its_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("missing.sqlite");
        let now = time::OffsetDateTime::UNIX_EPOCH;
        let historical = dir
            .path()
            .join(format!("write-audit.{}.sqlite", archive_timestamp(now)));
        tokio::fs::write(&historical, b"old archive").await.unwrap();
        assert!(archive_at(&source, dir.path(), now).await.is_err());
        assert_eq!(tokio::fs::read(&historical).await.unwrap(), b"old archive");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn archived_database_is_private_even_when_the_live_file_was_not() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("live.sqlite");
        tokio::fs::write(&source, b"legacy database").await.unwrap();
        tokio::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644))
            .await
            .unwrap();
        let archived = archive_at(&source, dir.path(), time::OffsetDateTime::UNIX_EPOCH)
            .await
            .unwrap();
        let mode = std::fs::metadata(&archived).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[tokio::test]
    async fn archive_collision_preserves_old_archive_and_current_database() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("live.sqlite");
        let now = time::OffsetDateTime::UNIX_EPOCH;
        let expected = dir
            .path()
            .join(format!("write-audit.{}.sqlite", archive_timestamp(now)));
        tokio::fs::write(&source, b"new database").await.unwrap();
        tokio::fs::write(&expected, b"old archive").await.unwrap();
        let actual = archive_at(&source, dir.path(), now).await.unwrap();
        assert_eq!(tokio::fs::read(&expected).await.unwrap(), b"old archive");
        assert_ne!(actual, expected);
        assert_eq!(tokio::fs::read(&actual).await.unwrap(), b"new database");
        assert!(!source.exists());
    }
}
