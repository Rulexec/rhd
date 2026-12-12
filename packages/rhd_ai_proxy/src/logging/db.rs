//! SQLite storage for chat logging (schema v5): connection management,
//! content-addressed request/response recording, and test read helpers.
//!
//! Follows the project's `Mutex<Connection>` pattern. All methods are
//! synchronous and must be called from `spawn_blocking` in async contexts.

use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::logging::blobs::{compress, decompress, get_blob, put_blob};
use crate::logging::chat_match::{chat_title, prefix_hashes, CHAT_TITLE_MAX_CHARS};
use crate::logging::classify::{classify_and_register, Classification};
use crate::logging::messages::{append_history, append_response};
use crate::logging::schema::{apply_schema, enable_incremental_auto_vacuum_if_fresh};
use crate::logging::spans::{
    decode_template, encode_raw_fallback, encode_span_template, extract_completions_spans,
    CompletionsSpanKind,
};

/// File name of the logging database inside the configured `logging.path` folder.
pub const DB_FILE_NAME: &str = "chats.sqlite3";

/// How long a writer waits for the database lock before failing. Long enough for
/// concurrent proxy processes sharing the database to queue their writes.
const BUSY_TIMEOUT: u64 = 5;

fn format_incompatible_schema(path: &str, found: i64, expected: i64) -> String {
    if found == 0 {
        format!(
            "logging database {path} has schema version 0 (unversioned v1), this build writes \
             version {expected}; delete or move the file to start fresh"
        )
    } else if found < expected {
        format!(
            "logging database {path} has schema version {found}, this build writes \
             version {expected}; run `rhd_ai_proxy migrate {path}` to migrate it in place"
        )
    } else {
        format!(
            "logging database {path} has schema version {found}, this build writes \
             version {expected}; a newer database needs a newer rhd_ai_proxy"
        )
    }
}

/// Errors from opening, reading, or writing the logging database.
#[derive(Debug, thiserror::Error)]
pub enum LoggingError {
    #[error("failed to create logging directory {path}: {source}")]
    DirCreate {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("logging database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("logging codec/template error: {0}")]
    Codec(String),
    #[error("{}", format_incompatible_schema(.path, *.found, *.expected))]
    IncompatibleSchema {
        path: String,
        found: i64,
        expected: i64,
    },
}

/// Handle to the logging database. Cheap to share via `Arc`.
pub struct LoggingDb {
    pub(super) conn: Mutex<Connection>,
}

/// A request being logged, recorded when the request arrives (before forwarding).
pub struct NewRequest {
    pub ts: String,
    pub method: String,
    pub path: String,
    pub model: Option<String>,
    pub stream: bool,
    pub request_body: Vec<u8>,
}

/// Outcome of recording a request: where it landed and how it was classified.
#[derive(Debug)]
pub struct RecordOutcome {
    pub request_id: i64,
    pub chat_id: i64,
    pub classification: Classification,
}

/// The recorded outcome of a logged request, persisted when its response finishes.
pub struct RequestCompletion {
    pub status: Option<u16>,
    pub duration_ms: i64,
    pub error: Option<String>,
    pub response_body: Vec<u8>,
    pub response_assembled: Option<String>,
    /// The `model` named by the reply; `None` without a reply naming one.
    pub response_model: Option<String>,
    /// The reply's `usage` as compact JSON text; `None` when absent.
    pub usage: Option<String>,
    /// All remaining top-level & `choices[0]` metadata as compact JSON text.
    pub response_meta: Option<String>,
}

/// Current UTC timestamp in RFC3339 format (`+00:00`).
pub(crate) fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Elapsed duration in fractional milliseconds.
fn ms(elapsed: std::time::Duration) -> f64 {
    elapsed.as_secs_f64() * 1000.0
}

/// Encodes a completions request body into `(codec, template)` and returns the
/// `blob_id` for each message in `messages` (reusing the exact span blobs when
/// span extraction succeeds).
fn store_completions_request_blobs(
    conn: &Connection,
    raw_body: &[u8],
    messages: &[serde_json::Value],
) -> Result<(i64, Vec<u8>, Vec<i64>), LoggingError> {
    if let Some(spans) = extract_completions_spans(raw_body) {
        let msg_span_count = spans
            .iter()
            .filter(|sp| matches!(sp.kind, CompletionsSpanKind::Message(_)))
            .count();
        if msg_span_count == messages.len() {
            let mut resolved = Vec::with_capacity(spans.len());
            let mut msg_blob_ids = vec![0i64; messages.len()];
            for sp in spans {
                let blob_id = put_blob(conn, &raw_body[sp.start..sp.end])?;
                if let CompletionsSpanKind::Message(idx) = sp.kind {
                    msg_blob_ids[idx] = blob_id;
                }
                resolved.push((sp.start, sp.end, blob_id));
            }
            let (codec, template) = encode_span_template(raw_body, &resolved);
            return Ok((codec, template, msg_blob_ids));
        }
    }
    let (codec, template) = encode_raw_fallback(raw_body);
    let mut msg_blob_ids = Vec::with_capacity(messages.len());
    for message in messages {
        let bytes = serde_json::to_vec(message).unwrap_or_default();
        msg_blob_ids.push(put_blob(conn, &bytes)?);
    }
    Ok((codec, template, msg_blob_ids))
}

impl LoggingDb {
    /// Opens (or creates) the logging database in `dir`.
    ///
    /// Fresh files get `PRAGMA auto_vacuum = INCREMENTAL` before page 1 is
    /// written so periodic SSE pruning can reclaim disk space. Pre-v5 files
    /// fail fast with [`LoggingError::IncompatibleSchema`] pointing to
    /// `rhd_ai_proxy migrate`.
    pub fn open(dir: &Path) -> Result<Self, LoggingError> {
        std::fs::create_dir_all(dir).map_err(|source| LoggingError::DirCreate {
            path: dir.display().to_string(),
            source,
        })?;
        let db_path = dir.join(DB_FILE_NAME);
        let conn = Connection::open(&db_path)?;
        conn.busy_timeout(std::time::Duration::from_secs(BUSY_TIMEOUT))?;
        enable_incremental_auto_vacuum_if_fresh(&conn)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        apply_schema(&conn, &db_path)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Records an incoming completions request in one transaction: classifies
    /// its history, registers new prefix hashes, deduplicates request spans
    /// into `blobs`, inserts `requests` + `raw`, and diff-appends `messages`.
    pub fn record_request(
        &self,
        request: &NewRequest,
        messages: &[serde_json::Value],
    ) -> Result<RecordOutcome, LoggingError> {
        let hashes = prefix_hashes(messages);
        let title = chat_title(messages, CHAT_TITLE_MAX_CHARS);
        let lock_started = Instant::now();
        let mut conn = self.conn.lock().unwrap();
        let lock_wait_ms = ms(lock_started.elapsed());
        let tx_started = Instant::now();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let classification =
            classify_and_register(&tx, &hashes, &title, request.model.as_deref())?;
        let chat_id = classification.chat_id();
        tx.execute(
            "INSERT INTO requests (chat_id, ts, method, path, model, stream)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                chat_id,
                request.ts,
                request.method,
                request.path,
                request.model,
                request.stream
            ],
        )?;
        let request_id = tx.last_insert_rowid();
        let (req_codec, req_template, msg_blob_ids) =
            store_completions_request_blobs(&tx, &request.request_body, messages)?;
        tx.execute(
            "INSERT INTO raw (request_id, request_codec, request_template)
             VALUES (?1, ?2, ?3)",
            params![request_id, req_codec, req_template],
        )?;
        append_history(&tx, chat_id, request_id, messages, &msg_blob_ids)?;
        tx.commit()?;
        tracing::debug!(
            op = "record",
            request_id,
            chat_id,
            lock_wait_ms,
            tx_ms = ms(tx_started.elapsed()),
            "logging db write"
        );
        Ok(RecordOutcome {
            request_id,
            chat_id,
            classification,
        })
    }

    /// Persists the outcome of a completions request: status, timing,
    /// compressed raw response bytes, reply metadata (`response_model`,
    /// `usage`, `response_meta`), and the assembled assistant message blob
    /// (also referenced by the response row in `messages`).
    pub fn complete_request(
        &self,
        request_id: i64,
        response_seq: i64,
        completion: &RequestCompletion,
    ) -> Result<(), LoggingError> {
        let (resp_codec, resp_data) = compress(&completion.response_body);
        let lock_started = Instant::now();
        let mut conn = self.conn.lock().unwrap();
        let lock_wait_ms = ms(lock_started.elapsed());
        let tx_started = Instant::now();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let assembled_blob_id = match completion.response_assembled.as_deref() {
            Some(assembled) => Some(put_blob(&tx, assembled.as_bytes())?),
            None => None,
        };
        tx.execute(
            "UPDATE requests
             SET status = ?1, duration_ms = ?2, error = ?3,
                 response_assembled_blob_id = ?4, response_model = ?6,
                 usage = ?7, response_meta = ?8
             WHERE id = ?5",
            params![
                completion.status.map(i64::from),
                completion.duration_ms,
                completion.error,
                assembled_blob_id,
                request_id,
                completion.response_model,
                completion.usage,
                completion.response_meta
            ],
        )?;
        tx.execute(
            "UPDATE raw
             SET response_codec = ?2, response_body = ?3, response_pruned = 0
             WHERE request_id = ?1",
            params![request_id, resp_codec, resp_data],
        )?;
        tx.execute(
            "UPDATE chats
             SET updated_at = ?2,
                 model = COALESCE((SELECT model FROM requests WHERE id = ?1), model)
             WHERE id = (SELECT chat_id FROM requests WHERE id = ?1)",
            params![request_id, now_rfc3339()],
        )?;
        let chat_id: Option<i64> = tx
            .query_row(
                "SELECT chat_id FROM requests WHERE id = ?1",
                params![request_id],
                |row| row.get(0),
            )
            .optional()?;
        if let (Some(chat_id), Some(blob_id), Some(assembled)) = (
            chat_id,
            assembled_blob_id,
            completion
                .response_assembled
                .as_deref()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()),
        ) {
            append_response(&tx, chat_id, request_id, response_seq, &assembled, blob_id)?;
        }
        tx.commit()?;
        tracing::debug!(
            op = "complete",
            request_id,
            lock_wait_ms,
            tx_ms = ms(tx_started.elapsed()),
            "logging db write"
        );
        Ok(())
    }

    /// Direct connection access for unit tests within this crate.
    #[cfg(test)]
    pub(crate) fn conn_for_tests(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap()
    }
}

/// Reconstructs the exact original HTTP request bytes for a logged completions
/// request from its stored template and referenced `blobs`.
pub fn read_raw_request_body(conn: &Connection, request_id: i64) -> Result<Vec<u8>, LoggingError> {
    let (codec, template): (i64, Vec<u8>) = conn.query_row(
        "SELECT request_codec, request_template FROM raw WHERE request_id = ?1",
        params![request_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    decode_template(conn, codec, &template)
}

/// Decompresses the stored raw response bytes for a logged completions request
/// (`None` while in flight or after 24-hour SSE pruning).
pub fn read_raw_response_body(
    conn: &Connection,
    request_id: i64,
) -> Result<Option<Vec<u8>>, LoggingError> {
    let (codec, data): (Option<i64>, Option<Vec<u8>>) = conn.query_row(
        "SELECT response_codec, response_body FROM raw WHERE request_id = ?1",
        params![request_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    match (codec, data) {
        (Some(codec), Some(bytes)) => Ok(Some(decompress(codec, &bytes)?)),
        _ => Ok(None),
    }
}

/// Reads and decompresses `requests.response_assembled_blob_id` as UTF-8 text.
pub fn read_response_assembled(
    conn: &Connection,
    request_id: i64,
) -> Result<Option<String>, LoggingError> {
    let blob_id: Option<i64> = conn.query_row(
        "SELECT response_assembled_blob_id FROM requests WHERE id = ?1",
        params![request_id],
        |row| row.get(0),
    )?;
    match blob_id {
        Some(id) => {
            let bytes = get_blob(conn, id)?;
            Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
        }
        None => Ok(None),
    }
}

#[cfg(test)]
#[path = "db_tests.rs"]
mod tests;
