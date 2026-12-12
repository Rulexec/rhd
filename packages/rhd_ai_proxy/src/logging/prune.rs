//! Periodic 24-hour SSE retention cleanup for the logging database.
//!
//! Streaming completions responses (`requests.stream = 1`) older than 24 hours
//! (by `requests.ts`, regardless of HTTP status or error) have their raw SSE
//! bytes dropped (`raw.response_body = NULL`, `response_codec = NULL`,
//! `response_pruned = 1`). All extracted metadata (`response_model`, `usage`,
//! `response_meta`, `response_assembled_blob_id`) stays intact, and
//! non-streaming responses (`stream = 0`) and Decisions replies are untouched.
//!
//! Runs on proxy startup and every 5 hours thereafter in a background task,
//! reclaiming freed pages via `PRAGMA incremental_vacuum`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, TransactionBehavior};

use crate::logging::db::{LoggingDb, LoggingError};

/// Raw SSE streams older than this many hours are pruned.
pub const SSE_RETENTION_HOURS: i64 = 24;

/// How often the proxy runs the background SSE cleanup sweep.
pub const SSE_PRUNE_INTERVAL: Duration = Duration::from_secs(5 * 3600);

/// Outcome of one SSE prune sweep.
#[derive(Debug, Clone, Copy)]
pub struct PruneStats {
    pub pruned_rows: usize,
    pub elapsed_ms: f64,
}

/// Computes the RFC3339 UTC (`+00:00`) cutoff timestamp 24 hours before `now`,
/// matching the format written by [`crate::logging::db::now_rfc3339`].
pub fn sse_cutoff_rfc3339(now: DateTime<Utc>) -> String {
    (now - chrono::Duration::hours(SSE_RETENTION_HOURS)).to_rfc3339()
}

/// Prunes raw SSE bodies for streaming requests with `ts < cutoff_ts` and
/// reclaims freed pages via `PRAGMA incremental_vacuum`.
pub(crate) fn prune_expired_sse_at(
    conn: &mut Connection,
    cutoff_ts: &str,
) -> Result<usize, LoggingError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let pruned = tx.execute(
        "UPDATE raw
         SET response_body = NULL, response_codec = NULL, response_pruned = 1
         WHERE response_body IS NOT NULL
           AND request_id IN (
               SELECT id FROM requests WHERE stream = 1 AND ts < ?1
           )",
        params![cutoff_ts],
    )?;
    tx.commit()?;
    if pruned > 0 {
        conn.execute_batch("PRAGMA incremental_vacuum;")?;
    }
    Ok(pruned)
}

impl LoggingDb {
    /// Runs one SSE cleanup sweep using the standard 24-hour cutoff from now.
    pub fn prune_expired_sse(&self) -> Result<PruneStats, LoggingError> {
        let cutoff = sse_cutoff_rfc3339(Utc::now());
        self.prune_expired_sse_before(&cutoff)
    }

    /// Runs one SSE cleanup sweep with an explicit RFC3339 cutoff timestamp.
    pub fn prune_expired_sse_before(&self, cutoff_ts: &str) -> Result<PruneStats, LoggingError> {
        let started = Instant::now();
        let mut conn = self.conn.lock().unwrap();
        let pruned_rows = prune_expired_sse_at(&mut conn, cutoff_ts)?;
        Ok(PruneStats {
            pruned_rows,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

/// Spawns the background task that prunes expired SSE bodies on startup and
/// once every [`SSE_PRUNE_INTERVAL`] (5 hours). Best-effort: failures log via
/// `tracing::warn!` and never affect the proxy.
pub fn spawn_sse_prune_task(db: Arc<LoggingDb>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(SSE_PRUNE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let db_clone = Arc::clone(&db);
            let result = tokio::task::spawn_blocking(move || db_clone.prune_expired_sse()).await;
            match result {
                Ok(Ok(stats)) => {
                    tracing::info!(
                        pruned_rows = stats.pruned_rows,
                        elapsed_ms = stats.elapsed_ms,
                        "sse retention cleanup completed"
                    );
                }
                Ok(Err(err)) => {
                    tracing::warn!(%err, "sse retention cleanup failed");
                }
                Err(err) => {
                    tracing::warn!(%err, "sse retention cleanup task panicked");
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::db::{NewRequest, RequestCompletion};
    use serde_json::json;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rhd_ai_proxy_prune_test_{name}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn seed_req(
        db: &LoggingDb,
        ts: &str,
        stream: bool,
        status: Option<u16>,
        error: Option<&str>,
        resp_body: Option<&[u8]>,
        user_msg: &str,
    ) -> i64 {
        let body = json!({
            "model": "gpt-4o",
            "stream": stream,
            "messages": [{"role": "user", "content": user_msg}]
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let msgs = body["messages"].as_array().unwrap().clone();
        let outcome = db
            .record_request(
                &NewRequest {
                    ts: ts.to_string(),
                    method: "POST".to_string(),
                    path: "/v1/chat/completions".to_string(),
                    model: Some("gpt-4o".to_string()),
                    stream,
                    request_body: raw,
                },
                &msgs,
            )
            .unwrap();
        if let Some(bytes) = resp_body {
            db.complete_request(
                outcome.request_id,
                1,
                &RequestCompletion {
                    status,
                    duration_ms: 10,
                    error: error.map(str::to_string),
                    response_body: bytes.to_vec(),
                    response_assembled: Some(r#"{"role":"assistant","content":"ok"}"#.to_string()),
                    response_model: Some("gpt-4o".to_string()),
                    usage: Some(r#"{"prompt_tokens":1}"#.to_string()),
                    response_meta: Some(r#"{"id":"gen-1"}"#.to_string()),
                },
            )
            .unwrap();
        }
        outcome.request_id
    }

    #[test]
    fn prunes_only_old_streaming_responses_regardless_of_status_and_keeps_metadata() {
        let dir = temp_dir("policy");
        let db = LoggingDb::open(&dir).unwrap();

        let cutoff = "2026-12-12T00:00:00+00:00";
        let old_ts = "2026-12-11T23:59:59+00:00";
        let fresh_ts = "2026-12-12T00:00:00+00:00";

        let old_stream_ok = seed_req(&db, old_ts, true, Some(200), None, Some(b"data: ok\n\n"), "a");
        let old_stream_err =
            seed_req(&db, old_ts, true, Some(500), Some("boom"), Some(b"err"), "b");
        let old_stream_null_status =
            seed_req(&db, old_ts, true, None, Some("net"), Some(b""), "c");
        let old_stream_inflight = seed_req(&db, old_ts, true, None, None, None, "d");
        let old_non_stream =
            seed_req(&db, old_ts, false, Some(200), None, Some(b"{\"ok\":1}"), "e");
        let fresh_stream =
            seed_req(&db, fresh_ts, true, Some(200), None, Some(b"data: fresh\n\n"), "f");

        let stats = db.prune_expired_sse_before(cutoff).unwrap();
        assert_eq!(stats.pruned_rows, 3);

        // Idempotent second run prunes 0.
        assert_eq!(db.prune_expired_sse_before(cutoff).unwrap().pruned_rows, 0);

        let conn = db.conn_for_tests();
        let state = |id: i64| -> (bool, Option<i64>, i64) {
            conn.query_row(
                "SELECT response_body IS NOT NULL, response_codec, response_pruned
                 FROM raw WHERE request_id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
        };

        assert_eq!(state(old_stream_ok), (false, None, 1));
        assert_eq!(state(old_stream_err), (false, None, 1));
        assert_eq!(state(old_stream_null_status), (false, None, 1));
        // In-flight had response_body = NULL already, so untouched.
        assert_eq!(state(old_stream_inflight), (false, None, 0));
        // Non-streaming and fresh streaming are preserved.
        assert_eq!(state(old_non_stream).0, true);
        assert_eq!(state(old_non_stream).2, 0);
        assert_eq!(state(fresh_stream).0, true);
        assert_eq!(state(fresh_stream).2, 0);

        // Metadata on the pruned request is still intact.
        let (rm, usage, meta, has_asm): (Option<String>, Option<String>, Option<String>, bool) =
            conn.query_row(
                "SELECT response_model, usage, response_meta, response_assembled_blob_id IS NOT NULL
                 FROM requests WHERE id = ?1",
                params![old_stream_ok],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(rm.as_deref(), Some("gpt-4o"));
        assert_eq!(usage.as_deref(), Some(r#"{"prompt_tokens":1}"#));
        assert_eq!(meta.as_deref(), Some(r#"{"id":"gen-1"}"#));
        assert!(has_asm);

        drop(conn);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
