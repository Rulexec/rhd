//! Unit tests for [`crate::logging::schema`] — extracted from schema.rs to
//! keep source files under the 400-line limit.

use super::*;
use crate::logging::db::LoggingError;
use std::path::PathBuf;

/// The two request tables in their version 3 shape, exactly as a version 3
/// proxy stored them (inline comments included: they are part of the stored
/// DDL). A database is downgraded to it by [`downgrade_request_tables`].
const V3_REQUEST_TABLES: &str = "
CREATE TABLE requests (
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
CREATE TABLE decision_requests (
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
";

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

/// The columns of one table, in declaration order.
fn columns_of(conn: &Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .unwrap();
    stmt.query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .map(|name| name.unwrap())
        .collect()
}

/// How often `column` occurs in `table` — once the upgrade added it, never.
fn occurrences_of(conn: &Connection, table: &str, column: &str) -> usize {
    columns_of(conn, table)
        .iter()
        .filter(|name| *name == column)
        .count()
}

/// Replaces the two request tables of a current database with their version 3
/// shape and stamps `version`, with one chat, one request and one decisions
/// request kept in them. With `decisions` off, `decision_requests` is dropped
/// instead (version 2 had no such table).
fn downgrade_request_tables(conn: &Connection, version: i64, decisions: bool) {
    conn.execute_batch("DROP TABLE requests; DROP TABLE decision_requests;")
        .unwrap();
    conn.execute_batch(V3_REQUEST_TABLES).unwrap();
    if !decisions {
        conn.execute_batch("DROP TABLE decision_requests;").unwrap();
    }
    conn.pragma_update(None, "user_version", version).unwrap();
    conn.execute_batch(
        "INSERT INTO chats (title, model, created_at, updated_at)
         VALUES ('kept', 'gpt-4o', 't0', 't0');
         INSERT INTO requests (chat_id, ts, method, path, model, stream, status, response_assembled)
         VALUES (1, 't1', 'POST', '/v1/chat/completions', 'gpt-4o', 0, 200, '{}');",
    )
    .unwrap();
    if decisions {
        conn.execute_batch(
            "INSERT INTO decision_requests (ts, path, model, status, provider, answers, request_body)
             VALUES ('t1', '/decisions', 'any', 200, 'alpha', '{}', '{}');",
        )
        .unwrap();
    }
}

/// Every version 4 column exists exactly once in its table.
fn assert_v4_columns(conn: &Connection) {
    for (table, column, _) in V4_COLUMNS {
        assert_eq!(
            occurrences_of(conn, table, column),
            1,
            "{table}.{column} appears {} times",
            occurrences_of(conn, table, column)
        );
    }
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
    assert_v4_columns(&conn);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stamped_v3_database_is_upgraded_in_place() {
    let dir = temp_dir("v3_upgrade");
    let db_path = dir.join("chats.sqlite3");
    let conn = open_raw(&dir);
    apply_schema(&conn, &db_path).unwrap();
    downgrade_request_tables(&conn, 3, true);
    drop(conn);

    let conn = open_raw(&dir);
    apply_schema(&conn, &db_path).unwrap();
    assert_eq!(version_of(&conn), SCHEMA_VERSION);
    assert_v4_columns(&conn);
    // The rows survive with NULL in the new columns, and the rest is intact.
    let (kept, new_columns_null): (i64, i64) = conn
        .query_row(
            "SELECT (SELECT COUNT(*) FROM chats WHERE title = 'kept'),
                    (SELECT COUNT(*) FROM requests
                      WHERE model = 'gpt-4o' AND status = 200 AND response_assembled = '{}'
                        AND response_model IS NULL AND usage IS NULL)
                  + (SELECT COUNT(*) FROM decision_requests
                      WHERE model = 'any' AND provider = 'alpha' AND answers = '{}'
                        AND response_model IS NULL AND usage IS NULL)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(kept, 1, "the existing chat survives the upgrade");
    assert_eq!(new_columns_null, 2);

    // Second call is a no-op: same version, same columns.
    let before = (
        columns_of(&conn, "requests"),
        columns_of(&conn, "decision_requests"),
    );
    apply_schema(&conn, &db_path).unwrap();
    assert_eq!(version_of(&conn), SCHEMA_VERSION);
    assert_eq!(
        (
            columns_of(&conn, "requests"),
            columns_of(&conn, "decision_requests")
        ),
        before
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stamped_v2_database_is_upgraded_in_place() {
    let dir = temp_dir("v2_upgrade");
    let db_path = dir.join("chats.sqlite3");
    let conn = open_raw(&dir);
    apply_schema(&conn, &db_path).unwrap();
    downgrade_request_tables(&conn, 2, false);
    drop(conn);

    let conn = open_raw(&dir);
    apply_schema(&conn, &db_path).unwrap();
    assert_eq!(version_of(&conn), SCHEMA_VERSION);
    // Each column is added exactly once: to the pre-existing `requests`, and
    // not again to the `decision_requests` the DDL just created with it.
    assert_v4_columns(&conn);
    let (kept, decisions): (i64, i64) = conn
        .query_row(
            "SELECT (SELECT COUNT(*) FROM chats WHERE title = 'kept'),
                    (SELECT COUNT(*) FROM decision_requests)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(kept, 1, "the existing chat survives the upgrade");
    assert_eq!(decisions, 0);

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
fn add_v4_columns_extends_a_table_without_touching_its_rows() {
    // The step on its own, on a table that predates the columns.
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(V3_REQUEST_TABLES).unwrap();
    conn.execute_batch(
        "INSERT INTO decision_requests (ts, path, model, request_body)
         VALUES ('t1', '/decisions', 'any', X'7b7d');",
    )
    .unwrap();

    add_v4_columns(&conn).unwrap();
    assert_v4_columns(&conn);
    // Idempotent: a second pass finds the columns and adds nothing.
    add_v4_columns(&conn).unwrap();
    assert_v4_columns(&conn);
    let (model, response_model, usage, body): (
        Option<String>,
        Option<String>,
        Option<String>,
        Vec<u8>,
    ) = conn
        .query_row(
            "SELECT model, response_model, usage, request_body FROM decision_requests",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(model.as_deref(), Some("any"));
    assert_eq!((response_model, usage), (None, None));
    assert_eq!(body, b"{}");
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
    conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    drop(conn);

    let conn = open_raw(&dir);
    assert!(matches!(
        apply_schema(&conn, &dir.join("chats.sqlite3")),
        Err(LoggingError::IncompatibleSchema { .. })
    ));
    let _ = std::fs::remove_dir_all(&dir);
}
