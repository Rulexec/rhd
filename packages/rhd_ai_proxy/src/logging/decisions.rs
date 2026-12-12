//! Decisions request logging (schema v5): one row in `decision_requests` plus
//! one row in `decision_raw` per request served by the Decisions endpoint.
//!
//! Large `state` and `questions` spans are deduplicated into the shared `blobs`
//! table and referenced both by `decision_requests.{state_blob_id, questions_blob_id}`
//! and by `decision_raw.request_template` (for 100% byte-exact reconstruction).

use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::Value;

use crate::logging::blobs::{compress, decompress, get_blob, put_blob};
use crate::logging::db::{now_rfc3339, LoggingDb, LoggingError};
use crate::logging::response_meta::{json_field, response_meta_json, text_field};
use crate::logging::spans::{
    decode_template, encode_raw_fallback, encode_span_template, extract_decision_spans,
    DecisionSpanKind,
};
use crate::timing::ExchangeTimings;

/// A decisions request being logged, from its arrival row to its reply.
pub struct DecisionLog {
    db: Arc<LoggingDb>,
    request_id: i64,
    started: Instant,
}

/// A decisions request on arrival: projected fields and raw request bytes.
pub struct NewDecision {
    pub ts: String,
    pub path: String,
    pub model: Option<String>,
    pub state: Option<String>,
    pub questions: Option<String>,
    pub request_body: Vec<u8>,
}

/// The reply of a decisions request, persisted when the response is returned.
pub struct DecisionCompletion {
    pub status: u16,
    pub duration_ms: i64,
    pub error: Option<String>,
    pub provider: Option<String>,
    pub attempts: u32,
    pub response_model: Option<String>,
    pub usage: Option<String>,
    pub answers: Option<String>,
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

/// `answers` and `error.message` of a reply body.
fn reply_fields(reply: &[u8]) -> (Option<String>, Option<String>) {
    let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(reply) else {
        return (None, None);
    };
    let message = body.get("error").and_then(|error| error.get("message"));
    (json_field(body.get("answers")), text_field(message))
}

/// Encodes a decisions request body into `(codec, template, state_blob_id,
/// questions_blob_id)`. When span extraction succeeds, `state` and `questions`
/// share the exact blob rows referenced by the byte-exact template.
pub(crate) fn store_decision_request_blobs(
    conn: &Connection,
    raw_body: &[u8],
    fallback_state: Option<&str>,
    fallback_questions: Option<&str>,
) -> Result<(i64, Vec<u8>, Option<i64>, Option<i64>), LoggingError> {
    if let Some(spans) = extract_decision_spans(raw_body) {
        let mut resolved = Vec::with_capacity(spans.len());
        let mut state_blob_id = None;
        let mut questions_blob_id = None;
        for sp in spans {
            let blob_id = put_blob(conn, &raw_body[sp.start..sp.end])?;
            match sp.kind {
                DecisionSpanKind::State => state_blob_id = Some(blob_id),
                DecisionSpanKind::Questions => questions_blob_id = Some(blob_id),
            }
            resolved.push((sp.start, sp.end, blob_id));
        }
        let (codec, template) = encode_span_template(raw_body, &resolved);
        return Ok((codec, template, state_blob_id, questions_blob_id));
    }
    let (codec, template) = encode_raw_fallback(raw_body);
    let state_blob_id = match fallback_state {
        Some(s) => Some(put_blob(conn, s.as_bytes())?),
        None => None,
    };
    let questions_blob_id = match fallback_questions {
        Some(q) => Some(put_blob(conn, q.as_bytes())?),
        None => None,
    };
    Ok((codec, template, state_blob_id, questions_blob_id))
}

/// Starts logging a decisions request: inserts its arrival rows.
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

fn ms(elapsed: Duration) -> f64 {
    elapsed.as_secs_f64() * 1000.0
}

impl LoggingDb {
    /// Inserts the arrival rows of a decisions request in one transaction.
    pub fn record_decision(&self, record: &NewDecision) -> Result<i64, LoggingError> {
        let lock_started = Instant::now();
        let mut conn = self.conn.lock().unwrap();
        let lock_wait_ms = ms(lock_started.elapsed());
        let tx_started = Instant::now();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (req_codec, req_template, state_blob_id, questions_blob_id) =
            store_decision_request_blobs(
                &tx,
                &record.request_body,
                record.state.as_deref(),
                record.questions.as_deref(),
            )?;
        tx.execute(
            "INSERT INTO decision_requests (ts, path, model, state_blob_id, questions_blob_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                record.ts,
                record.path,
                record.model,
                state_blob_id,
                questions_blob_id
            ],
        )?;
        let request_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO decision_raw (decision_id, request_codec, request_template)
             VALUES (?1, ?2, ?3)",
            params![request_id, req_codec, req_template],
        )?;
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

    /// Completes the rows of a decisions request in one transaction.
    pub fn complete_decision(
        &self,
        request_id: i64,
        completion: &DecisionCompletion,
    ) -> Result<(), LoggingError> {
        let (resp_codec, resp_data) = compress(&completion.response_body);
        let lock_started = Instant::now();
        let mut conn = self.conn.lock().unwrap();
        let lock_wait_ms = ms(lock_started.elapsed());
        let tx_started = Instant::now();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE decision_requests
             SET status = ?2, duration_ms = ?3, error = ?4, provider = ?5, attempts = ?6,
                 answers = ?7, response_model = ?8, usage = ?9
             WHERE id = ?1",
            params![
                request_id,
                i64::from(completion.status),
                completion.duration_ms,
                completion.error,
                completion.provider,
                i64::from(completion.attempts),
                completion.answers,
                completion.response_model,
                completion.usage
            ],
        )?;
        tx.execute(
            "UPDATE decision_raw
             SET response_codec = ?2, response_body = ?3
             WHERE decision_id = ?1",
            params![request_id, resp_codec, resp_data],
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

/// Reconstructs the exact original HTTP request bytes for a decisions request.
pub fn read_decision_request_body(
    conn: &Connection,
    decision_id: i64,
) -> Result<Vec<u8>, LoggingError> {
    let (codec, template): (i64, Vec<u8>) = conn.query_row(
        "SELECT request_codec, request_template FROM decision_raw WHERE decision_id = ?1",
        params![decision_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    decode_template(conn, codec, &template)
}

/// Decompresses the stored raw response bytes for a decisions request.
pub fn read_decision_response_body(
    conn: &Connection,
    decision_id: i64,
) -> Result<Option<Vec<u8>>, LoggingError> {
    let (codec, data): (Option<i64>, Option<Vec<u8>>) = conn.query_row(
        "SELECT response_codec, response_body FROM decision_raw WHERE decision_id = ?1",
        params![decision_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    match (codec, data) {
        (Some(codec), Some(bytes)) => Ok(Some(decompress(codec, &bytes)?)),
        _ => Ok(None),
    }
}

/// Reads an optional `blobs.id` reference as UTF-8 text.
pub fn read_optional_blob_text(
    conn: &Connection,
    blob_id: Option<i64>,
) -> Result<Option<String>, LoggingError> {
    match blob_id {
        Some(id) => Ok(Some(String::from_utf8_lossy(&get_blob(conn, id)?).into_owned())),
        None => Ok(None),
    }
}

#[cfg(test)]
#[path = "decisions_tests.rs"]
mod decisions_tests;
