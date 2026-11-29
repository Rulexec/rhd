//! Decisions request logging: one row per request served by the Decisions
//! endpoint, inserted once the request body has been read and completed with
//! the reply at the single exit of the handler (`proxy::decisions::reply`).
//!
//! Like [`crate::logging::capture`] this is best-effort: the database work runs
//! on the blocking pool, every failure is reported via `tracing`, and nothing
//! here ever affects the reply. Bodies are written to the database but never
//! logged.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{params, TransactionBehavior};
use serde_json::Value;

use crate::logging::db::{now_rfc3339, LoggingDb, LoggingError};
use crate::logging::response_meta::{json_field, response_meta_json, text_field};
use crate::timing::ExchangeTimings;

/// A decisions request being logged, from its arrival row to its reply.
pub struct DecisionLog {
    db: Arc<LoggingDb>,
    request_id: i64,
    /// Arrival of the request; the reply's `duration_ms` is measured from here.
    started: Instant,
}

/// A decisions request on arrival: the projected request fields and the body
/// exactly as received. Persisted by [`LoggingDb::record_decision`].
pub struct NewDecision {
    pub ts: String,
    pub path: String,
    /// The client's top-level `model` as requested.
    pub model: Option<String>,
    /// Compact JSON text of the request's `state`; `None` when absent or `null`.
    pub state: Option<String>,
    /// Compact JSON text of the request's `questions`; `None` when absent or `null`.
    pub questions: Option<String>,
    pub request_body: Vec<u8>,
}

/// The reply of a decisions request, persisted when the response is returned.
pub struct DecisionCompletion {
    pub status: u16,
    pub duration_ms: i64,
    /// `error.message` of a failed reply; `None` on success.
    pub error: Option<String>,
    /// The provider that answered; `None` when none did.
    pub provider: Option<String>,
    /// Providers tried; `0` when the proxy rejected the request.
    pub attempts: u32,
    /// The `model` named by the reply — the model that served the request when
    /// the requested one is the `anyModel` alias; `None` without an answer.
    pub response_model: Option<String>,
    /// The reply's `usage` as compact JSON text (`input_tokens`, `output_tokens`,
    /// `cost` in the OpenRouter shape); `None` when it carries none.
    pub usage: Option<String>,
    /// Compact JSON text of the reply's `answers`; `None` when absent or `null`.
    pub answers: Option<String>,
    /// The JSON reply exactly as sent.
    pub response_body: Vec<u8>,
}

/// The projected fields of a decisions request body.
pub struct DecisionFields {
    pub model: Option<String>,
    pub state: Option<String>,
    pub questions: Option<String>,
}

/// `model`, `state` and `questions` of a request body. Tolerant: a body that is
/// not a JSON object yields no fields, and so does any field of another shape.
fn request_fields(raw: &[u8]) -> DecisionFields {
    let mut fields = DecisionFields {
        model: None,
        state: None,
        questions: None,
    };
    let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(raw) else {
        return fields;
    };
    fields.model = text_field(body.get("model"));
    fields.state = json_field(body.get("state"));
    fields.questions = json_field(body.get("questions"));
    fields
}

/// `answers` and `error.message` of a reply body, as compact JSON text and as
/// text. Anything missing, `null`, of another shape or in a non-JSON body
/// yields `None`.
fn reply_fields(reply: &[u8]) -> (Option<String>, Option<String>) {
    let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(reply) else {
        return (None, None);
    };
    let message = body.get("error").and_then(|error| error.get("message"));
    (json_field(body.get("answers")), text_field(message))
}

/// Starts logging a decisions request: inserts its arrival row. Returns `None`
/// when the insert failed (already reported via `tracing`).
pub async fn start_decision_logging(
    db: Arc<LoggingDb>,
    path: &str,
    raw: &[u8],
    timings: &ExchangeTimings,
) -> Option<DecisionLog> {
    let fields = request_fields(raw);
    let request = NewDecision {
        ts: now_rfc3339(),
        path: path.to_string(),
        model: fields.model,
        state: fields.state,
        questions: fields.questions,
        request_body: raw.to_vec(),
    };
    let result = tokio::task::spawn_blocking({
        let db = Arc::clone(&db);
        move || db.record_decision(&request)
    })
    .await;
    match result {
        Ok(Ok(request_id)) => Some(DecisionLog {
            db,
            request_id,
            started: timings.request_received(),
        }),
        Ok(Err(err)) => {
            tracing::warn!(%err, "failed to log incoming decisions request");
            None
        }
        Err(err) => {
            tracing::warn!(%err, "decisions logging task panicked");
            None
        }
    }
}

/// Completes the row of a started decisions request with the reply that goes
/// to the client. A no-op without a log; best-effort.
pub async fn finish_decision_logging(
    log: Option<DecisionLog>,
    status: u16,
    reply: &[u8],
    provider: Option<&str>,
    attempts: u32,
) {
    let Some(log) = log else {
        return;
    };
    let (answers, error) = reply_fields(reply);
    let meta = response_meta_json(reply);
    let completion = DecisionCompletion {
        status,
        duration_ms: log.started.elapsed().as_millis() as i64,
        error,
        provider: provider.map(str::to_string),
        attempts,
        response_model: meta.model,
        usage: meta.usage,
        answers,
        response_body: reply.to_vec(),
    };
    let (db, request_id) = (log.db, log.request_id);
    let result =
        tokio::task::spawn_blocking(move || db.complete_decision(request_id, &completion)).await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::warn!(%err, request_id, "failed to log decisions response");
        }
        Err(err) => {
            tracing::warn!(%err, request_id, "decisions response logging task panicked");
        }
    }
}

/// Elapsed duration in fractional milliseconds.
fn ms(elapsed: Duration) -> f64 {
    elapsed.as_secs_f64() * 1000.0
}

impl LoggingDb {
    /// Inserts the arrival row of a decisions request in one transaction: the
    /// projected request fields and the raw body. `status` stays `NULL` until
    /// [`complete_decision`](Self::complete_decision). Returns the row id.
    pub fn record_decision(&self, record: &NewDecision) -> Result<i64, LoggingError> {
        let lock_started = Instant::now();
        let mut conn = self.conn.lock().unwrap();
        let lock_wait_ms = ms(lock_started.elapsed());
        let tx_started = Instant::now();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO decision_requests (ts, path, model, state, questions, request_body)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                record.ts,
                record.path,
                record.model,
                record.state,
                record.questions,
                record.request_body
            ],
        )?;
        let request_id = tx.last_insert_rowid();
        tx.commit()?;
        tracing::debug!(
            op = "record_decision",
            request_id,
            lock_wait_ms,
            tx_ms = ms(tx_started.elapsed()),
            "logging db write"
        );
        Ok(request_id)
    }

    /// Completes the row of a decisions request in one transaction: status,
    /// timing, the answering provider, the attempts, the reply's `model`, its
    /// projected `answers` / `error.message` and `usage`, and the raw reply.
    pub fn complete_decision(
        &self,
        request_id: i64,
        completion: &DecisionCompletion,
    ) -> Result<(), LoggingError> {
        let lock_started = Instant::now();
        let mut conn = self.conn.lock().unwrap();
        let lock_wait_ms = ms(lock_started.elapsed());
        let tx_started = Instant::now();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE decision_requests
             SET status = ?2, duration_ms = ?3, error = ?4, provider = ?5, attempts = ?6,
                 answers = ?7, response_body = ?8, response_model = ?9, usage = ?10
             WHERE id = ?1",
            params![
                request_id,
                i64::from(completion.status),
                completion.duration_ms,
                completion.error,
                completion.provider,
                i64::from(completion.attempts),
                completion.answers,
                completion.response_body,
                completion.response_model,
                completion.usage
            ],
        )?;
        tx.commit()?;
        tracing::debug!(
            op = "complete_decision",
            request_id,
            lock_wait_ms,
            tx_ms = ms(tx_started.elapsed()),
            "logging db write"
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "decisions_tests.rs"]
mod decisions_tests;
