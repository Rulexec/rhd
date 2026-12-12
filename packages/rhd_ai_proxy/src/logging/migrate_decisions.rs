//! Sequential streaming copy of `decision_requests` → v5 (`decision_requests` +
//! `decision_raw`) for [`crate::logging::migrate`].

use std::collections::HashMap;

use rusqlite::{params, Connection};

use crate::logging::blobs::{compress, put_blob_cached};
use crate::logging::migrate::MigrateError;
use crate::logging::migrate_copy::has_column;
use crate::logging::response_meta::response_meta_json;
use crate::logging::spans::{
    encode_raw_fallback, encode_span_template, extract_decision_spans, DecisionSpanKind,
};

pub(super) fn copy_decisions(
    src: &Connection,
    dst: &mut Connection,
    blob_cache: &mut HashMap<[u8; 32], i64>,
) -> Result<i64, MigrateError> {
    let has_v4 = has_column(src, "decision_requests", "response_model")?;
    let sql = if has_v4 {
        "SELECT id, ts, path, model, status, duration_ms, error, provider, attempts,
                state, questions, answers, response_model, usage, request_body, response_body
         FROM decision_requests ORDER BY id"
    } else {
        "SELECT id, ts, path, model, status, duration_ms, error, provider, attempts,
                state, questions, answers, NULL, NULL, request_body, response_body
         FROM decision_requests ORDER BY id"
    };
    let mut read = src.prepare(sql)?;
    let mut rows = read.query([])?;
    let tx = dst.transaction()?;
    let mut count = 0i64;

    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let ts: String = row.get(1)?;
        let path: String = row.get(2)?;
        let model: Option<String> = row.get(3)?;
        let status: Option<i64> = row.get(4)?;
        let duration_ms: Option<i64> = row.get(5)?;
        let error: Option<String> = row.get(6)?;
        let provider: Option<String> = row.get(7)?;
        let attempts: Option<i64> = row.get(8)?;
        let state_col: Option<String> = row.get(9)?;
        let questions_col: Option<String> = row.get(10)?;
        let answers: Option<String> = row.get(11)?;
        let existing_rm: Option<String> = row.get(12)?;
        let existing_usage: Option<String> = row.get(13)?;
        let request_body: Vec<u8> = row.get(14)?;
        let response_body: Option<Vec<u8>> = row.get(15)?;

        let (req_codec, req_template, state_blob_id, questions_blob_id) = encode_decision_cached(
            &tx,
            &request_body,
            state_col.as_deref(),
            questions_col.as_deref(),
            blob_cache,
        )?;
        let (response_model, usage, resp_codec, resp_data) = match response_body {
            Some(bytes) => {
                let meta = response_meta_json(&bytes);
                let (c, d) = compress(&bytes);
                (
                    existing_rm.or(meta.model),
                    existing_usage.or(meta.usage),
                    Some(c),
                    Some(d),
                )
            }
            None => (existing_rm, existing_usage, None, None),
        };

        {
            let mut write_dec = tx.prepare_cached(
                "INSERT INTO decision_requests
                     (id, ts, path, model, status, duration_ms, error, provider, attempts,
                      state_blob_id, questions_blob_id, answers, response_model, usage)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?;
            write_dec.execute(params![
                id,
                ts,
                path,
                model,
                status,
                duration_ms,
                error,
                provider,
                attempts,
                state_blob_id,
                questions_blob_id,
                answers,
                response_model,
                usage
            ])?;
        }
        {
            let mut write_raw = tx.prepare_cached(
                "INSERT INTO decision_raw
                     (decision_id, request_codec, request_template, response_codec, response_body)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            write_raw.execute(params![id, req_codec, req_template, resp_codec, resp_data])?;
        }

        count += 1;
        if count % 10000 == 0 {
            tracing::info!(
                decisions = count,
                unique_blobs = blob_cache.len(),
                "migration progress (decisions)"
            );
        }
    }

    tx.commit()?;
    Ok(count)
}

fn encode_decision_cached(
    conn: &Connection,
    raw_body: &[u8],
    fallback_state: Option<&str>,
    fallback_questions: Option<&str>,
    blob_cache: &mut HashMap<[u8; 32], i64>,
) -> Result<(i64, Vec<u8>, Option<i64>, Option<i64>), MigrateError> {
    if let Some(spans) = extract_decision_spans(raw_body) {
        let mut resolved = Vec::with_capacity(spans.len());
        let mut state_blob_id = None;
        let mut questions_blob_id = None;
        for sp in spans {
            let blob_id = put_blob_cached(conn, &raw_body[sp.start..sp.end], blob_cache)?;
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
        Some(s) => Some(put_blob_cached(conn, s.as_bytes(), blob_cache)?),
        None => None,
    };
    let questions_blob_id = match fallback_questions {
        Some(q) => Some(put_blob_cached(conn, q.as_bytes(), blob_cache)?),
        None => None,
    };
    Ok((codec, template, state_blob_id, questions_blob_id))
}
