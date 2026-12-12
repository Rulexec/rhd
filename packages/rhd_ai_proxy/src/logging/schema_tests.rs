//! Unit tests for [`crate::logging::schema`] — extracted from schema.rs to
//! keep source files under the 400-line limit.

use super::*;
use crate::logging::db::{LoggingDb, LoggingError};
use std::path::PathBuf;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhd_ai_proxy_schema_test_{name}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open_raw(dir: &Path) -> Connection {
    Connection::open(dir.join("chats.sqlite3")).unwrap()
}

fn version_of(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn fresh_database_gets_v5_schema_incremental_auto_vacuum_and_version_stamp() {
    let dir = temp_dir("fresh");
    let _db = LoggingDb::open(&dir).unwrap();
    let conn = open_raw(&dir);
    assert_eq!(version_of(&conn), SCHEMA_VERSION);

    // auto_vacuum: 2 = INCREMENTAL
    let auto_vacuum: i64 = conn
        .query_row("PRAGMA auto_vacuum", [], |row| row.get(0))
        .unwrap();
    assert_eq!(auto_vacuum, 2);

    // Idempotent on re-apply.
    apply_schema(&conn, &dir.join("chats.sqlite3")).unwrap();
    assert_eq!(version_of(&conn), SCHEMA_VERSION);

    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN
             ('blobs', 'chats', 'prefix_hashes', 'requests', 'raw', 'messages',
              'decision_requests', 'decision_raw')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 8);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stamped_pre_v5_databases_are_rejected_with_migrate_hint() {
    for old_version in [2i64, 3, 4] {
        let dir = temp_dir(&format!("old_v{old_version}"));
        let db_path = dir.join("chats.sqlite3");
        let conn = open_raw(&dir);
        conn.execute_batch(
            "CREATE TABLE chats (id INTEGER PRIMARY KEY, title TEXT NOT NULL, model TEXT,
                                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", old_version)
            .unwrap();
        drop(conn);

        let conn = open_raw(&dir);
        match apply_schema(&conn, &db_path) {
            Err(err @ LoggingError::IncompatibleSchema { found, expected, .. }) => {
                assert_eq!(found, old_version);
                assert_eq!(expected, SCHEMA_VERSION);
                let msg = err.to_string();
                assert!(
                    msg.contains("rhd_ai_proxy migrate"),
                    "expected migrate hint in: {msg}"
                );
            }
            other => panic!("expected IncompatibleSchema for v{old_version}, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn v1_database_without_version_is_rejected() {
    let dir = temp_dir("v1");
    let conn = open_raw(&dir);
    conn.execute_batch(
        "CREATE TABLE chats (id INTEGER PRIMARY KEY, title TEXT NOT NULL, model TEXT,
                             created_at TEXT NOT NULL, updated_at TEXT NOT NULL);",
    )
    .unwrap();
    drop(conn);

    let conn = open_raw(&dir);
    match apply_schema(&conn, &dir.join("chats.sqlite3")) {
        Err(err @ LoggingError::IncompatibleSchema { found, .. }) => {
            assert_eq!(found, 0);
            assert!(err.to_string().contains("delete or move"));
        }
        other => panic!("expected IncompatibleSchema, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn future_schema_version_is_rejected() {
    let dir = temp_dir("future");
    let conn = open_raw(&dir);
    apply_schema(&conn, &dir.join("chats.sqlite3")).unwrap();
    conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    drop(conn);

    let conn = open_raw(&dir);
    match apply_schema(&conn, &dir.join("chats.sqlite3")) {
        Err(err @ LoggingError::IncompatibleSchema { found, .. }) => {
            assert_eq!(found, SCHEMA_VERSION + 1);
            assert!(err.to_string().contains("newer rhd_ai_proxy"));
        }
        other => panic!("expected IncompatibleSchema, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
