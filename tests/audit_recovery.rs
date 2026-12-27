//! Recovery remains visible until completion and archive publication never clobbers.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
use second_brain_rs::vault::audit::{
    AuditInput, VaultWriteAuditStore, WriteActor, rotate_write_audit_if_needed,
};
use serde_json::json;
fn input() -> AuditInput {
    AuditInput {
        operation: "create_note".into(),
        path: "pending.md".into(),
        base_sha256: None,
        metadata: json!({}),
        actor: WriteActor::new("tester"),
    }
}
// The v0.5.2 schema, before actor columns existed.
const V052_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS write_audit(id INTEGER PRIMARY KEY AUTOINCREMENT,operation TEXT NOT NULL CHECK(operation IN ('create_note','replace_note','update_frontmatter','replace_section_by_marker','delete_note','hard_delete_note')),path TEXT NOT NULL,base_sha256 TEXT,result_sha256 TEXT NOT NULL,metadata_json TEXT NOT NULL DEFAULT '{}',created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')));
CREATE TABLE IF NOT EXISTS write_audit_attempts(id INTEGER PRIMARY KEY AUTOINCREMENT,attempt_id TEXT NOT NULL,event_type TEXT NOT NULL CHECK(event_type IN ('started','succeeded','failed')),operation TEXT CHECK(operation IN ('create_note','replace_note','update_frontmatter','replace_section_by_marker','delete_note','hard_delete_note')),path TEXT,base_sha256 TEXT,result_sha256 TEXT,error_message TEXT,metadata_json TEXT NOT NULL DEFAULT '{}',created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),CHECK((event_type='started' AND operation IS NOT NULL AND path IS NOT NULL) OR (event_type='succeeded' AND result_sha256 IS NOT NULL) OR (event_type='failed' AND error_message IS NOT NULL)));";

#[test]
fn upgrades_v052_audit_schema_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.sqlite");
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(V052_SCHEMA).unwrap();
        db.execute(
            "INSERT INTO write_audit(operation,path,result_sha256) VALUES('create_note','old.md','h')",
            [],
        )
        .unwrap();
    }
    let store = VaultWriteAuditStore::open(&path).unwrap();
    store.record_write(&input(), "new").unwrap();
    let rows = store.list_recent_writes(None).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["subject"], "tester");
    assert!(rows[1].get("subject").is_none());
}

#[tokio::test]
async fn durable_audit_records_each_actor() {
    use std::{collections::HashSet, sync::Arc};

    use second_brain_rs::vault::{
        policy::PathPolicy,
        writer::{VaultWriter, VaultWriterOptions},
    };
    let dir = tempfile::tempdir().unwrap();
    let audit = Arc::new(VaultWriteAuditStore::open(&dir.path().join("audit.sqlite")).unwrap());
    let writer = VaultWriter::new(
        VaultWriterOptions {
            vault_root: dir.path().into(),
            cooldown_seconds: 0,
            blocked_paths: PathPolicy::default(),
            quarantined_paths: HashSet::new(),
            trash_path: ".trash/mcp".into(),
            audit_best_effort: false,
        },
        Some(Arc::clone(&audit)),
    );
    let alice = WriteActor::new("alice").with_client_id("cli");
    let bob = WriteActor::new("bob");
    writer.create_note(&alice, "a.md", "a", None).await.unwrap();
    writer.create_note(&bob, "b.md", "b", None).await.unwrap();
    let rows = audit.list_recent_writes(None).unwrap();
    assert_eq!(rows[0]["subject"], "bob");
    assert_eq!(rows[1]["subject"], "alice");
    assert_eq!(rows[1]["clientId"], "cli");
    assert!(rows[0].get("clientId").is_none());
    let pending = audit.list_incomplete_writes(None).unwrap();
    assert_eq!(pending, Vec::<serde_json::Value>::new());
}
#[tokio::test]
async fn retention_defers_while_pending_attempts_need_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.sqlite");
    let archive = dir.path().join("archive");
    let store = VaultWriteAuditStore::open(&path).unwrap();
    store.record_write(&input(), "one").unwrap();
    store.record_write(&input(), "two").unwrap();
    let pending = store.record_write_started(&input()).unwrap();
    drop(store);
    assert!(
        rotate_write_audit_if_needed(&path, &archive, 1)
            .await
            .unwrap()
            .is_none()
    );
    let store = VaultWriteAuditStore::open(&path).unwrap();
    assert_eq!(store.list_incomplete_writes(None).unwrap().len(), 1);
    assert_eq!(store.list_recent_writes(None).unwrap().len(), 2);
    store
        .record_write_failed(&pending, "operator reconciled interrupted attempt")
        .unwrap();
    drop(store);
    assert!(
        rotate_write_audit_if_needed(&path, &archive, 1)
            .await
            .unwrap()
            .is_some()
    );
}
#[test]
fn completion_failure_keeps_attempt_in_recovery_and_rolls_back_success() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.sqlite");
    let store = VaultWriteAuditStore::open(&path).unwrap();
    let pending = store.record_write_started(&input()).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER fail_provenance BEFORE INSERT ON write_audit BEGIN SELECT RAISE(ABORT, 'simulated disk full'); END;").unwrap();
    assert!(
        store
            .record_write_completed(&input(), Some(&pending), "hash")
            .is_err()
    );
    assert_eq!(store.list_incomplete_writes(None).unwrap().len(), 1);
    assert_eq!(
        store.list_recent_writes(None).unwrap(),
        Vec::<serde_json::Value>::new()
    );
    let terminals: i64 = db
        .query_row(
            "SELECT count(*) FROM write_audit_attempts WHERE event_type='succeeded'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(terminals, 0);
    db.execute_batch("DROP TRIGGER fail_provenance;").unwrap();
    store
        .record_write_completed(&input(), Some(&pending), "hash")
        .unwrap();
    assert_eq!(
        store.list_incomplete_writes(None).unwrap(),
        Vec::<serde_json::Value>::new()
    );
    assert_eq!(store.list_recent_writes(None).unwrap().len(), 1);
}
#[test]
fn completion_without_start_still_records_best_effort_provenance() {
    let store = VaultWriteAuditStore::open(std::path::Path::new(":memory:")).unwrap();
    store
        .record_write_completed(&input(), None, "hash")
        .unwrap();
    assert_eq!(store.list_recent_writes(None).unwrap().len(), 1);
    assert_eq!(
        store.list_incomplete_writes(None).unwrap(),
        Vec::<serde_json::Value>::new()
    );
}

#[test]
fn terminal_insert_failure_does_not_create_provenance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.sqlite");
    let store = VaultWriteAuditStore::open(&path).unwrap();
    let pending = store.record_write_started(&input()).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER fail_terminal BEFORE INSERT ON write_audit_attempts WHEN NEW.event_type='succeeded' BEGIN SELECT RAISE(ABORT, 'simulated disk full'); END;").unwrap();
    assert!(
        store
            .record_write_completed(&input(), Some(&pending), "hash")
            .is_err()
    );
    assert_eq!(store.list_incomplete_writes(None).unwrap().len(), 1);
    assert_eq!(
        store.list_recent_writes(None).unwrap(),
        Vec::<serde_json::Value>::new()
    );
}

#[tokio::test]
async fn writer_preserves_completed_note_and_pending_recovery_on_audit_failure() {
    use std::{collections::HashSet, sync::Arc};

    use second_brain_rs::vault::{
        policy::PathPolicy,
        writer::{VaultWriter, VaultWriterOptions},
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.sqlite");
    let audit = Arc::new(VaultWriteAuditStore::open(&path).unwrap());
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER fail_provenance BEFORE INSERT ON write_audit BEGIN SELECT RAISE(ABORT, 'simulated disk full'); END;").unwrap();
    let writer = VaultWriter::new(
        VaultWriterOptions {
            vault_root: dir.path().into(),
            cooldown_seconds: 0,
            blocked_paths: PathPolicy::default(),
            quarantined_paths: HashSet::new(),
            trash_path: ".trash/mcp".into(),
            audit_best_effort: false,
        },
        Some(Arc::clone(&audit)),
    );
    let result = writer
        .create_note(&WriteActor::new("test"), "completed.md", "complete", None)
        .await
        .unwrap();
    assert_eq!(result.path, "completed.md");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("completed.md")).unwrap(),
        "complete"
    );
    assert_eq!(
        audit.list_recent_writes(None).unwrap(),
        Vec::<serde_json::Value>::new()
    );
    assert_eq!(audit.list_incomplete_writes(None).unwrap().len(), 1);
}

#[tokio::test]
async fn rotating_absent_database_has_no_filesystem_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("absent.sqlite");
    let archive = dir.path().join("archive");
    assert!(
        rotate_write_audit_if_needed(&path, &archive, 1)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!path.exists());
    assert!(!archive.exists());
}

fn failing_start_store(dir: &std::path::Path) -> std::sync::Arc<VaultWriteAuditStore> {
    let path = dir.join("audit.sqlite");
    let audit = std::sync::Arc::new(VaultWriteAuditStore::open(&path).unwrap());
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER fail_start BEFORE INSERT ON write_audit_attempts BEGIN SELECT RAISE(ABORT, 'simulated disk full'); END;").unwrap();
    audit
}

fn writer_with(
    dir: &std::path::Path,
    audit: std::sync::Arc<VaultWriteAuditStore>,
    best_effort: bool,
) -> second_brain_rs::vault::writer::VaultWriter {
    use second_brain_rs::vault::{
        policy::PathPolicy,
        writer::{VaultWriter, VaultWriterOptions},
    };
    VaultWriter::new(
        VaultWriterOptions {
            vault_root: dir.into(),
            cooldown_seconds: 0,
            blocked_paths: PathPolicy::default(),
            quarantined_paths: std::collections::HashSet::new(),
            trash_path: ".trash/mcp".into(),
            audit_best_effort: best_effort,
        },
        Some(audit),
    )
}

#[tokio::test]
async fn audit_start_failure_blocks_the_write_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let writer = writer_with(dir.path(), failing_start_store(dir.path()), false);
    let err = writer
        .create_note(&WriteActor::new("test"), "blocked.md", "x", None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "audit_unavailable");
    assert!(!dir.path().join("blocked.md").exists());
}

#[tokio::test]
async fn audit_start_failure_is_tolerated_when_best_effort() {
    let dir = tempfile::tempdir().unwrap();
    let writer = writer_with(dir.path(), failing_start_store(dir.path()), true);
    writer
        .create_note(&WriteActor::new("test"), "allowed.md", "x", None)
        .await
        .unwrap();
    assert!(dir.path().join("allowed.md").exists());
}

#[cfg(unix)]
#[test]
fn read_only_audit_database_fails_to_open() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.sqlite");
    drop(VaultWriteAuditStore::open(&path).unwrap());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    assert!(VaultWriteAuditStore::open(&path).is_err());
}
