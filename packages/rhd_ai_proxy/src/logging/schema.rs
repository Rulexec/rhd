//! Logging database schema: DDL, version stamping, and the open-time version guard.
//!
//! Schema version 2 introduced branch-aware chat identity (`prefix_hashes.len`) and
//! the normalized `messages` table; version 3 adds the `decision_requests` table
//! (one row per Decisions request). The version is stamped in `PRAGMA user_version`.
//!
//! A database stamped with an older version is upgraded in place when the proxy
//! opens it: [`apply_schema`] re-applies the DDL — every statement is
//! `CREATE … IF NOT EXISTS`, so existing tables are left alone and only what is
//! missing is created — and stamps the new version. **Upgrades are additive**: a
//! future change that alters existing tables needs an explicit step there. An
//! unversioned (v1) file and a database written by a newer build are rejected.

use std::path::Path;

use rusqlite::Connection;

/// Schema version written to `PRAGMA user_version`.
pub const SCHEMA_VERSION: i64 = 3;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS chats (
    id         INTEGER PRIMARY KEY,
    title      TEXT NOT NULL,
    model      TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

-- Prefix-hash chain per chat: element i covers messages 0..=i. Single owner per hash,
-- first registrant wins; a chat's frontier is its MAX(len) row.
CREATE TABLE IF NOT EXISTS prefix_hashes (
    hash    BLOB PRIMARY KEY,
    chat_id INTEGER NOT NULL REFERENCES chats(id),
    len     INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_prefix_hashes_chat ON prefix_hashes(chat_id, len);

CREATE TABLE IF NOT EXISTS requests (
    id                 INTEGER PRIMARY KEY,
    chat_id            INTEGER NOT NULL REFERENCES chats(id),
    ts                 TEXT NOT NULL,
    method             TEXT NOT NULL,
    path               TEXT NOT NULL,
    model              TEXT,
    stream             INTEGER NOT NULL DEFAULT 0,
    status             INTEGER,
    duration_ms        INTEGER,
    error              TEXT,
    response_assembled TEXT
);

CREATE TABLE IF NOT EXISTS raw (
    request_id    INTEGER PRIMARY KEY REFERENCES requests(id),
    request_body  BLOB NOT NULL,
    response_body BLOB
);

-- Normalized conversation per chat: request histories diff-appended, plus assembled
-- responses. message_json is the comparison basis; the rest are projections.
CREATE TABLE IF NOT EXISTS messages (
    id           INTEGER PRIMARY KEY,
    chat_id      INTEGER NOT NULL REFERENCES chats(id),
    seq          INTEGER NOT NULL,
    role         TEXT NOT NULL,
    message_json TEXT NOT NULL,
    content      TEXT,
    tool_calls   TEXT,
    tool_call_id TEXT,
    name         TEXT,
    source       TEXT NOT NULL CHECK (source IN ('history', 'response')),
    request_id   INTEGER NOT NULL REFERENCES requests(id),
    UNIQUE (chat_id, seq)
);

-- One row per request served by the Decisions endpoint. Inserted on arrival
-- with the projected request fields; completed with the reply.
CREATE TABLE IF NOT EXISTS decision_requests (
    id            INTEGER PRIMARY KEY,
    ts            TEXT NOT NULL,
    path          TEXT NOT NULL,
    -- The client's top-level `model` as requested: the anyModel alias or a listed model.
    model         TEXT,
    -- HTTP status sent to the client; NULL while the request is in flight.
    status        INTEGER,
    -- Arrival to reply, in ms.
    duration_ms   INTEGER,
    -- `error.message` of a failed reply; NULL on success.
    error         TEXT,
    -- Name of the provider that answered; NULL when none did.
    provider      TEXT,
    -- Providers tried; 0 when the proxy rejected the request.
    attempts      INTEGER,
    -- Request `state` and `questions`, reply `answers`: compact JSON text.
    state         TEXT,
    questions     TEXT,
    answers       TEXT,
    -- The request exactly as received and the JSON reply exactly as sent.
    request_body  BLOB NOT NULL,
    response_body BLOB
);

CREATE INDEX IF NOT EXISTS idx_requests_chat ON requests(chat_id, id);
";

/// Applies the schema on a fresh database and enforces the version guard. The
/// connection must already have WAL and foreign keys configured; `db_path` is the
/// database file path (used in error messages).
pub fn apply_schema(
    conn: &Connection,
    db_path: &Path,
) -> Result<(), crate::logging::db::LoggingError> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    let has_chats: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'chats')",
        [],
        |row| row.get(0),
    )?;
    match (version, has_chats) {
        // Fresh file: apply the schema and stamp the version.
        (0, false) => {
            conn.execute_batch(SCHEMA)?;
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            Ok(())
        }
        // A stamped version below the current one is upgraded in place: re-apply
        // the additive DDL (existing tables are left untouched) and stamp.
        (found, true) if found > 0 && found < SCHEMA_VERSION => {
            conn.execute_batch(SCHEMA)?;
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            Ok(())
        }
        // Version 0 with tables is a v1 database from before versioning; a newer
        // version was written by a newer build. Neither can be opened.
        _ => Err(crate::logging::db::LoggingError::IncompatibleSchema {
            path: db_path.display().to_string(),
            found: version,
            expected: SCHEMA_VERSION,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::db::LoggingError;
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
    fn fresh_database_gets_schema_and_version_stamp() {
        let dir = temp_dir("fresh");
        let conn = open_raw(&dir);
        apply_schema(&conn, &dir.join("chats.sqlite3")).unwrap();
        assert_eq!(version_of(&conn), SCHEMA_VERSION);
        // Idempotent on re-apply.
        apply_schema(&conn, &dir.join("chats.sqlite3")).unwrap();
        assert_eq!(version_of(&conn), SCHEMA_VERSION);

        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN
                 ('chats', 'prefix_hashes', 'requests', 'raw', 'messages', 'decision_requests')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 6);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stamped_v2_database_is_upgraded_in_place() {
        let dir = temp_dir("v2_upgrade");
        let db_path = dir.join("chats.sqlite3");
        let conn = open_raw(&dir);
        apply_schema(&conn, &db_path).unwrap();
        // Shape a v2 database: no decision_requests table, version stamped 2, a chat.
        conn.execute_batch("DROP TABLE decision_requests;").unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.execute_batch(
            "INSERT INTO chats (title, model, created_at, updated_at)
             VALUES ('kept', 'gpt-4o', 't0', 't0');",
        )
        .unwrap();
        drop(conn);

        let conn = open_raw(&dir);
        apply_schema(&conn, &db_path).unwrap();
        assert_eq!(version_of(&conn), SCHEMA_VERSION);
        let table_back: i64 = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table'
                               AND name = 'decision_requests')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(table_back, 1);
        let (titles, requests): (i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM chats WHERE title = 'kept'),
                        (SELECT COUNT(*) FROM decision_requests)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(titles, 1, "the existing chat survives the upgrade");
        assert_eq!(requests, 0);

        // Second call is a no-op: same version, same database objects.
        let objects = |conn: &Connection| -> i64 {
            conn.query_row("SELECT COUNT(*) FROM sqlite_master", [], |row| row.get(0))
                .unwrap()
        };
        let before = objects(&conn);
        apply_schema(&conn, &db_path).unwrap();
        assert_eq!(version_of(&conn), SCHEMA_VERSION);
        assert_eq!(objects(&conn), before);
        let _ = std::fs::remove_dir_all(&dir);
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
            Err(LoggingError::IncompatibleSchema { path, found, .. }) => {
                assert!(path.ends_with("chats.sqlite3"));
                assert_eq!(found, 0);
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
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1).unwrap();
        drop(conn);

        let conn = open_raw(&dir);
        assert!(matches!(
            apply_schema(&conn, &dir.join("chats.sqlite3")),
            Err(LoggingError::IncompatibleSchema { .. })
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
