//! Logging database schema: DDL, version stamping, and the open-time version guard.
//!
//! Schema version 2 introduced branch-aware chat identity (`prefix_hashes.len`) and
//! the normalized `messages` table; version 3 adds the `decision_requests` table
//! (one row per Decisions request); version 4 adds `response_model` and `usage`
//! to both `requests` and `decision_requests`. The version is stamped in
//! `PRAGMA user_version`.
//!
//! A database stamped with an older version is upgraded in place when the proxy
//! opens it: [`apply_schema`] re-applies the DDL — every statement is
//! `CREATE … IF NOT EXISTS`, so existing tables are left alone and only what is
//! missing is created — then runs the column additions a re-applied DDL cannot
//! make on an existing table ([`add_v4_columns`]), and stamps the new version.
//! **Upgrades are additive**: columns are only ever added (nullable, no default),
//! and a change that alters existing columns needs an explicit step here. An
//! unversioned (v1) file and a database written by a newer build are rejected.

use std::path::Path;

use rusqlite::Connection;

/// Schema version written to `PRAGMA user_version`.
pub const SCHEMA_VERSION: i64 = 4;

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
    response_assembled TEXT,
    -- The `model` named by the reply: the dated version, or the model a router
    -- or an `anyModel` chain actually picked. NULL without a reply.
    response_model     TEXT,
    -- The reply's `usage` object as compact JSON text; NULL when it has none
    -- (a failed exchange, or a stream the client did not ask usage for).
    usage              TEXT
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
    -- The `model` named by the reply, i.e. the model that served the request
    -- when `model` above is the anyModel alias; NULL without an answer.
    response_model TEXT,
    -- The reply's `usage` object as compact JSON text; NULL when it has none.
    usage         TEXT,
    -- The request exactly as received and the JSON reply exactly as sent.
    request_body  BLOB NOT NULL,
    response_body BLOB
);

CREATE INDEX IF NOT EXISTS idx_requests_chat ON requests(chat_id, id);
";

/// The columns version 4 added to the two request tables.
const V4_COLUMNS: [(&str, &str, &str); 4] = [
    ("requests", "response_model", "TEXT"),
    ("requests", "usage", "TEXT"),
    ("decision_requests", "response_model", "TEXT"),
    ("decision_requests", "usage", "TEXT"),
];

/// Adds the version 4 columns to tables that predate them. `CREATE … IF NOT
/// EXISTS` leaves an existing table untouched, so a re-applied DDL cannot extend
/// it; a table the DDL just created (v2 had no `decision_requests`) already has
/// the columns and is skipped.
fn add_v4_columns(conn: &Connection) -> rusqlite::Result<()> {
    for (table, column, decl) in V4_COLUMNS {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let has_column = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .any(|name| name.as_deref() == Ok(column));
        drop(stmt);
        if !has_column {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl};"))?;
        }
    }
    Ok(())
}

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
        // the additive DDL (existing tables are left untouched), add the columns
        // existing tables lack, and stamp.
        (found, true) if found > 0 && found < SCHEMA_VERSION => {
            conn.execute_batch(SCHEMA)?;
            add_v4_columns(conn)?;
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
#[path = "schema_tests.rs"]
mod tests;
