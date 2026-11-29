//! SQLite storage for chat logging: schema, connection management, and queries.
//!
//! Follows the project's `Mutex<Connection>` pattern. All methods are synchronous and
//! must be called from `spawn_blocking` in async contexts.
//!
//! Chat attribution is content-based (see [`crate::logging::classify`]); one
//! [`LoggingDb::record_request`] transaction classifies the history, registers prefix
//! hashes, inserts the request row, and appends the history's messages atomically.

use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::logging::chat_match::{chat_title, prefix_hashes, CHAT_TITLE_MAX_CHARS};
use crate::logging::classify::{classify_and_register, Classification};
use crate::logging::messages::{append_history, append_response};
use crate::logging::schema::apply_schema;

/// File name of the logging database inside the configured `logging.path` folder.
pub const DB_FILE_NAME: &str = "chats.sqlite3";

/// How long a writer waits for the database lock before failing. Long enough for
/// concurrent proxy processes sharing the database to queue their writes.
const BUSY_TIMEOUT: u64 = 5;

/// Errors from opening or writing the logging database.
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
    #[error(
        "logging database {path} has schema version {found}, this build writes \
         version {expected}; an unversioned database must be deleted or moved to start \
         fresh, a newer one needs a newer rhd_ai_proxy"
    )]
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
    /// The `model` named by the reply (see [`crate::logging::response_meta`]);
    /// `None` without a reply naming one.
    pub response_model: Option<String>,
    /// The reply's `usage` as compact JSON text; `None` when it carries none.
    pub usage: Option<String>,
}

/// Current UTC timestamp in RFC3339 format.
pub(crate) fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Elapsed duration in fractional milliseconds.
fn ms(elapsed: std::time::Duration) -> f64 {
    elapsed.as_secs_f64() * 1000.0
}

impl LoggingDb {
    /// Opens (or creates) the logging database in `dir`.
    ///
    /// Creates the directory when missing, enables WAL and foreign keys, and applies
    /// the schema idempotently. Multiple proxy processes may share one database:
    /// WAL permits concurrent readers plus serialized writers, and the busy timeout
    /// makes concurrent writers queue instead of failing with `SQLITE_BUSY`.
    ///
    /// Fails fast on databases with an unknown schema version (see
    /// [`LoggingError::IncompatibleSchema`]).
    pub fn open(dir: &Path) -> Result<Self, LoggingError> {
        std::fs::create_dir_all(dir).map_err(|source| LoggingError::DirCreate {
            path: dir.display().to_string(),
            source,
        })?;
        let conn = Connection::open(dir.join(DB_FILE_NAME))?;
        conn.busy_timeout(std::time::Duration::from_secs(BUSY_TIMEOUT))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        apply_schema(&conn, &dir.join(DB_FILE_NAME))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Records an incoming request in one transaction: classifies its history
    /// (retry / continuation / branch / new chat), registers new prefix hashes,
    /// inserts the request row with its raw original body, and diff-appends the
    /// history's messages.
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
        // IMMEDIATE takes the write lock up front so concurrent proxy processes queue
        // before reading, keeping classification race-free.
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
        tx.execute(
            "INSERT INTO raw (request_id, request_body) VALUES (?1, ?2)",
            params![request_id, request.request_body],
        )?;
        append_history(&tx, chat_id, request_id, messages)?;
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

    /// Persists the outcome of a request: status, timing, raw response bytes, the
    /// reply's `model` and `usage`, and the assembled assistant message — which is
    /// also appended to the chat's `messages` sequence at `response_seq` (the
    /// originating request's history length). Also touches the chat's `updated_at`
    /// and `model`.
    pub fn complete_request(
        &self,
        request_id: i64,
        response_seq: i64,
        completion: &RequestCompletion,
    ) -> Result<(), LoggingError> {
        let lock_started = Instant::now();
        let mut conn = self.conn.lock().unwrap();
        let lock_wait_ms = ms(lock_started.elapsed());
        let tx_started = Instant::now();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE requests
             SET status = ?1, duration_ms = ?2, error = ?3, response_assembled = ?4,
                 response_model = ?6, usage = ?7
             WHERE id = ?5",
            params![
                completion.status.map(i64::from),
                completion.duration_ms,
                completion.error,
                completion.response_assembled,
                request_id,
                completion.response_model,
                completion.usage
            ],
        )?;
        tx.execute(
            "UPDATE raw SET response_body = ?2 WHERE request_id = ?1",
            params![request_id, completion.response_body],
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
        if let (Some(chat_id), Some(assembled)) = (
            chat_id,
            completion
                .response_assembled
                .as_deref()
                .and_then(|assembled| serde_json::from_str::<serde_json::Value>(assembled).ok()),
        ) {
            append_response(&tx, chat_id, request_id, response_seq, &assembled)?;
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

#[cfg(test)]
#[path = "db_tests.rs"]
mod tests;
