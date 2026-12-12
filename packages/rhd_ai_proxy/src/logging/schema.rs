//! Logging database schema (version 5): DDL, version stamping, and the
//! open-time version guard.
//!
//! Schema version 5 replaces raw per-request payload duplication with a shared
//! content-addressed `blobs` table (`blake3` + optional zstd), byte-exact span
//! templates in `raw` and `decision_raw`, hash-diffed `messages` pointing at
//! `blobs`, `requests.response_meta` for non-message SSE/JSON metadata, and
//! `raw.response_pruned` for 24-hour SSE retention.
//!
//! Fresh files enable `PRAGMA auto_vacuum = INCREMENTAL` before creating tables
//! so periodic SSE pruning can return freed pages to the OS. Pre-v5 stamped
//! databases (v2–v4) are NOT upgraded inline on proxy startup — run
//! `rhd_ai_proxy migrate <path>` offline.

use std::path::Path;

use rusqlite::Connection;

/// Schema version written to `PRAGMA user_version`.
pub const SCHEMA_VERSION: i64 = 5;

/// Complete schema v5 DDL (also used by [`crate::logging::migrate`] when
/// constructing a fresh v5 target file).
pub(crate) const SCHEMA: &str = "
-- Shared content-addressed blob pool (message slices, tools arrays, assembled
-- replies, Decisions state & questions). Hash is 32-byte blake3 of the
-- uncompressed bytes; codec: 0 = raw, 1 = zstd.
CREATE TABLE IF NOT EXISTS blobs (
    id    INTEGER PRIMARY KEY,
    hash  BLOB UNIQUE NOT NULL,
    codec INTEGER NOT NULL,
    data  BLOB NOT NULL
);

CREATE TABLE IF NOT EXISTS chats (
    id         INTEGER PRIMARY KEY,
    title      TEXT NOT NULL,
    model      TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

-- Prefix-hash chain per chat: element i covers messages 0..=i. Single owner per
-- hash, first registrant wins; a chat's frontier is its MAX(len) row.
CREATE TABLE IF NOT EXISTS prefix_hashes (
    hash    BLOB PRIMARY KEY,
    chat_id INTEGER NOT NULL REFERENCES chats(id),
    len     INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_prefix_hashes_chat ON prefix_hashes(chat_id, len);

CREATE TABLE IF NOT EXISTS requests (
    id                         INTEGER PRIMARY KEY,
    chat_id                    INTEGER NOT NULL REFERENCES chats(id),
    ts                         TEXT NOT NULL,
    method                     TEXT NOT NULL,
    path                       TEXT NOT NULL,
    model                      TEXT,
    stream                     INTEGER NOT NULL DEFAULT 0,
    status                     INTEGER,
    duration_ms                INTEGER,
    error                      TEXT,
    -- Assembled assistant message JSON stored in `blobs`; NULL if unparseable/absent.
    response_assembled_blob_id INTEGER REFERENCES blobs(id),
    -- The `model` named by the reply; NULL without a reply naming one.
    response_model             TEXT,
    -- The reply's `usage` object as compact JSON text; NULL when absent.
    usage                      TEXT,
    -- All remaining top-level & choices[0] metadata as compact JSON text; NULL when absent.
    response_meta              TEXT
);
CREATE INDEX IF NOT EXISTS idx_requests_chat ON requests(chat_id, id);

CREATE TABLE IF NOT EXISTS raw (
    request_id       INTEGER PRIMARY KEY REFERENCES requests(id),
    request_codec    INTEGER NOT NULL,
    -- Binary framing (tag 0x00 raw fallback, tag 0x01 byte-exact span template).
    request_template BLOB NOT NULL,
    response_codec   INTEGER,
    -- Compressed raw response bytes; NULL while in flight or once 24h SSE cleanup pruned it.
    response_body    BLOB,
    -- 1 once 24h SSE cleanup dropped response_body; 0 otherwise.
    response_pruned  INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_raw_active_response
    ON raw(request_id) WHERE response_body IS NOT NULL;

-- Normalized conversation per chat: request histories diff-appended by
-- canonical_hash, plus assembled responses. Payload bytes live in `blobs`
-- (shared with `raw` request spans and `requests.response_assembled_blob_id`).
CREATE TABLE IF NOT EXISTS messages (
    id             INTEGER PRIMARY KEY,
    chat_id        INTEGER NOT NULL REFERENCES chats(id),
    seq            INTEGER NOT NULL,
    role           TEXT NOT NULL,
    -- 32-byte blake3 of comparable_canonical(msg) (sorted keys, finish_reason stripped).
    canonical_hash BLOB NOT NULL,
    blob_id        INTEGER NOT NULL REFERENCES blobs(id),
    tool_call_id   TEXT,
    name           TEXT,
    source         TEXT NOT NULL CHECK (source IN ('history', 'response')),
    request_id     INTEGER NOT NULL REFERENCES requests(id),
    UNIQUE (chat_id, seq)
);

-- One row per request served by the Decisions endpoint. Large state/questions
-- payloads live in `blobs`, and full raw bodies live in `decision_raw`.
CREATE TABLE IF NOT EXISTS decision_requests (
    id                INTEGER PRIMARY KEY,
    ts                TEXT NOT NULL,
    path              TEXT NOT NULL,
    model             TEXT,
    status            INTEGER,
    duration_ms       INTEGER,
    error             TEXT,
    provider          TEXT,
    attempts          INTEGER,
    state_blob_id     INTEGER REFERENCES blobs(id),
    questions_blob_id INTEGER REFERENCES blobs(id),
    answers           TEXT,
    response_model    TEXT,
    usage             TEXT
);

CREATE TABLE IF NOT EXISTS decision_raw (
    decision_id      INTEGER PRIMARY KEY REFERENCES decision_requests(id),
    request_codec    INTEGER NOT NULL,
    -- Binary framing (tag 0x00 raw fallback, tag 0x01 byte-exact span template over state/questions).
    request_template BLOB NOT NULL,
    response_codec   INTEGER,
    response_body    BLOB
);
";

/// Enables incremental auto-vacuum if the database has no pages yet (SQLite
/// requires `auto_vacuum` to be configured before page 1 is allocated).
pub(crate) fn enable_incremental_auto_vacuum_if_fresh(conn: &Connection) -> rusqlite::Result<()> {
    let page_count: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    if page_count == 0 {
        conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")?;
    }
    Ok(())
}

/// Applies schema v5 on a fresh database and enforces the version guard.
///
/// Pre-v5 databases (`user_version` 0..5) and newer databases (`> 5`) are
/// rejected with [`crate::logging::db::LoggingError::IncompatibleSchema`].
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
        (0, false) => {
            enable_incremental_auto_vacuum_if_fresh(conn)?;
            conn.execute_batch(SCHEMA)?;
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            Ok(())
        }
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
