//! Per-table sequential streaming copy routines for [`crate::logging::migrate`].
//!
//! Separated from `migrate.rs` to keep every Rust source file under 400 lines.

use std::collections::HashMap;

use rusqlite::{params, Connection};
use serde_json::Value;

use crate::logging::blobs::{compress, put_blob_cached};
use crate::logging::messages::canonical_hash;
use crate::logging::migrate::MigrateError;
use crate::logging::response_meta::{response_meta_json, response_meta_sse};
use crate::logging::spans::{
    encode_raw_fallback, encode_span_template, extract_completions_spans, CompletionsSpanKind,
};
use crate::logging::sse::{assemble_sse_message, extract_message_json};

pub(super) fn copy_chats(src: &Connection, dst: &mut Connection) -> Result<i64, MigrateError> {
    let tx = dst.transaction()?;
    let mut read =
        src.prepare("SELECT id, title, model, created_at, updated_at FROM chats ORDER BY id")?;
    let mut write = tx.prepare(
        "INSERT INTO chats (id, title, model, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut rows = read.query([])?;
    let mut count = 0i64;
    while let Some(row) = rows.next()? {
        write.execute(params![
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ])?;
        count += 1;
    }
    drop(write);
    tx.commit()?;
    Ok(count)
}

pub(super) fn copy_prefix_hashes(
    src: &Connection,
    dst: &mut Connection,
) -> Result<i64, MigrateError> {
    let tx = dst.transaction()?;
    let mut read = src.prepare("SELECT hash, chat_id, len FROM prefix_hashes")?;
    let mut write =
        tx.prepare("INSERT INTO prefix_hashes (hash, chat_id, len) VALUES (?1, ?2, ?3)")?;
    let mut rows = read.query([])?;
    let mut count = 0i64;
    while let Some(row) = rows.next()? {
        write.execute(params![
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ])?;
        count += 1;
    }
    drop(write);
    tx.commit()?;
    Ok(count)
}

/// Streams `requests` and `raw` in ascending primary-key lockstep so SQLite
/// performs pure sequential scans across multi-GB databases (avoiding random
/// overflow-page seeks). Backfills `response_model`, `usage`, `response_meta`,
/// and reasoning-aware `response_assembled` before dropping expired SSE.
pub(super) fn copy_requests_and_raw(
    src: &Connection,
    dst: &mut Connection,
    cutoff_ts: &str,
    blob_cache: &mut HashMap<[u8; 32], i64>,
    canonical_to_blob: &mut HashMap<[u8; 32], i64>,
) -> Result<(i64, usize), MigrateError> {
    let has_v4 = has_column(src, "requests", "response_model")?;
    let req_sql = if has_v4 {
        "SELECT id, chat_id, ts, method, path, model, stream, status, duration_ms, error,
                response_assembled, response_model, usage
         FROM requests ORDER BY id"
    } else {
        "SELECT id, chat_id, ts, method, path, model, stream, status, duration_ms, error,
                response_assembled, NULL, NULL
         FROM requests ORDER BY id"
    };
    let mut read_req = src.prepare(req_sql)?;
    let mut read_raw =
        src.prepare("SELECT request_id, request_body, response_body FROM raw ORDER BY request_id")?;
    let mut req_rows = read_req.query([])?;
    let mut raw_rows = read_raw.query([])?;
    let mut pending_raw = next_raw_row(&mut raw_rows)?;

    let tx = dst.transaction()?;
    let mut count = 0i64;
    let mut pruned_sse = 0usize;

    while let Some(req) = req_rows.next()? {
        let id: i64 = req.get(0)?;
        let chat_id: i64 = req.get(1)?;
        let ts: String = req.get(2)?;
        let method: String = req.get(3)?;
        let path: String = req.get(4)?;
        let model: Option<String> = req.get(5)?;
        let stream: i64 = req.get(6)?;
        let status: Option<i64> = req.get(7)?;
        let duration_ms: Option<i64> = req.get(8)?;
        let error: Option<String> = req.get(9)?;
        let existing_assembled: Option<String> = req.get(10)?;
        let existing_rm: Option<String> = req.get(11)?;
        let existing_usage: Option<String> = req.get(12)?;

        while let Some((raw_id, _, _)) = &pending_raw {
            if *raw_id < id {
                pending_raw = next_raw_row(&mut raw_rows)?;
            } else {
                break;
            }
        }
        let matched_raw = match &pending_raw {
            Some((raw_id, _, _)) if *raw_id == id => pending_raw.take(),
            _ => None,
        };
        if matched_raw.is_some() && pending_raw.is_none() {
            pending_raw = next_raw_row(&mut raw_rows)?;
        }

        let (req_body_opt, resp_body_opt) = match matched_raw {
            Some((_, rb, rsb)) => (Some(rb), rsb),
            None => (None, None),
        };

        let (response_model, usage, response_meta, assembled_str) = extract_backfilled_response(
            stream != 0,
            resp_body_opt.as_deref(),
            existing_assembled,
            existing_rm,
            existing_usage,
        );
        let assembled_blob_id = match assembled_str.as_deref() {
            Some(text) => {
                let blob_id = put_blob_cached(&tx, text.as_bytes(), blob_cache)?;
                if let Ok(val) = serde_json::from_str::<Value>(text) {
                    canonical_to_blob
                        .entry(canonical_hash(&val))
                        .or_insert(blob_id);
                }
                Some(blob_id)
            }
            None => None,
        };

        {
            let mut write_req = tx.prepare_cached(
                "INSERT INTO requests
                     (id, chat_id, ts, method, path, model, stream, status, duration_ms, error,
                      response_assembled_blob_id, response_model, usage, response_meta)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?;
            write_req.execute(params![
                id,
                chat_id,
                ts,
                method,
                path,
                model,
                stream,
                status,
                duration_ms,
                error,
                assembled_blob_id,
                response_model,
                usage,
                response_meta
            ])?;
        }

        if let Some(req_body) = req_body_opt {
            let (req_codec, req_template) =
                encode_completions_cached(&tx, &req_body, blob_cache, canonical_to_blob)?;
            let (resp_codec, resp_data, resp_pruned): (Option<i64>, Option<Vec<u8>>, i64) =
                match resp_body_opt {
                    Some(_) if stream != 0 && ts.as_str() < cutoff_ts => {
                        pruned_sse += 1;
                        (None, None, 1)
                    }
                    Some(bytes) => {
                        let (c, d) = compress(&bytes);
                        (Some(c), Some(d), 0)
                    }
                    None => (None, None, 0),
                };
            let mut write_raw = tx.prepare_cached(
                "INSERT INTO raw
                     (request_id, request_codec, request_template, response_codec,
                      response_body, response_pruned)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            write_raw.execute(params![
                id,
                req_codec,
                req_template,
                resp_codec,
                resp_data,
                resp_pruned
            ])?;
        }

        count += 1;
        if count % 5000 == 0 {
            tracing::info!(
                requests = count,
                unique_blobs = blob_cache.len(),
                pruned_sse,
                "migration progress (requests)"
            );
        }
    }

    tx.commit()?;
    Ok((count, pruned_sse))
}

fn next_raw_row(
    rows: &mut rusqlite::Rows<'_>,
) -> Result<Option<(i64, Vec<u8>, Option<Vec<u8>>)>, rusqlite::Error> {
    match rows.next()? {
        Some(row) => Ok(Some((row.get(0)?, row.get(1)?, row.get(2)?))),
        None => Ok(None),
    }
}

fn encode_completions_cached(
    conn: &Connection,
    raw_body: &[u8],
    blob_cache: &mut HashMap<[u8; 32], i64>,
    canonical_to_blob: &mut HashMap<[u8; 32], i64>,
) -> Result<(i64, Vec<u8>), MigrateError> {
    if let Some(spans) = extract_completions_spans(raw_body) {
        let mut resolved = Vec::with_capacity(spans.len());
        for sp in spans {
            let slice = &raw_body[sp.start..sp.end];
            let blob_id = put_blob_cached(conn, slice, blob_cache)?;
            if matches!(sp.kind, CompletionsSpanKind::Message(_)) {
                if let Ok(val) = serde_json::from_slice::<Value>(slice) {
                    canonical_to_blob
                        .entry(canonical_hash(&val))
                        .or_insert(blob_id);
                }
            }
            resolved.push((sp.start, sp.end, blob_id));
        }
        Ok(encode_span_template(raw_body, &resolved))
    } else {
        Ok(encode_raw_fallback(raw_body))
    }
}

fn extract_backfilled_response(
    is_stream: bool,
    response_body: Option<&[u8]>,
    existing_assembled: Option<String>,
    existing_rm: Option<String>,
    existing_usage: Option<String>,
) -> (Option<String>, Option<String>, Option<String>, Option<String>) {
    let Some(bytes) = response_body.filter(|b| !b.is_empty()) else {
        return (existing_rm, existing_usage, None, existing_assembled);
    };
    let looks_json = !is_stream
        || bytes
            .iter()
            .find(|b| !b.is_ascii_whitespace())
            .is_some_and(|&b| b == b'{');
    let (meta, assembled) = if looks_json && serde_json::from_slice::<Value>(bytes).is_ok() {
        (response_meta_json(bytes), extract_message_json(bytes))
    } else {
        (response_meta_sse(bytes), assemble_sse_message(bytes))
    };
    (
        existing_rm.or(meta.model),
        existing_usage.or(meta.usage),
        meta.extra,
        assembled.map(|v| v.to_string()).or(existing_assembled),
    )
}

pub(super) fn copy_messages(
    src: &Connection,
    dst: &mut Connection,
    blob_cache: &mut HashMap<[u8; 32], i64>,
    canonical_to_blob: &HashMap<[u8; 32], i64>,
) -> Result<i64, MigrateError> {
    let mut read = src.prepare(
        "SELECT id, chat_id, seq, role, message_json, tool_call_id, name, source, request_id
         FROM messages ORDER BY id",
    )?;
    let mut rows = read.query([])?;
    let tx = dst.transaction()?;
    let mut count = 0i64;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let chat_id: i64 = row.get(1)?;
        let seq: i64 = row.get(2)?;
        let role: String = row.get(3)?;
        let message_json: String = row.get(4)?;
        let tool_call_id: Option<String> = row.get(5)?;
        let name: Option<String> = row.get(6)?;
        let source: String = row.get(7)?;
        let request_id: i64 = row.get(8)?;

        let ch = match serde_json::from_str::<Value>(&message_json) {
            Ok(val) => canonical_hash(&val),
            Err(_) => *blake3::hash(message_json.as_bytes()).as_bytes(),
        };
        let blob_id = match canonical_to_blob.get(&ch) {
            Some(&existing) => existing,
            None => put_blob_cached(&tx, message_json.as_bytes(), blob_cache)?,
        };
        let mut write = tx.prepare_cached(
            "INSERT INTO messages
                 (id, chat_id, seq, role, canonical_hash, blob_id, tool_call_id, name,
                  source, request_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        write.execute(params![
            id,
            chat_id,
            seq,
            role,
            ch.as_slice(),
            blob_id,
            tool_call_id,
            name,
            source,
            request_id
        ])?;
        count += 1;
    }
    tx.commit()?;
    Ok(count)
}

pub(super) fn count_rows(conn: &Connection, table: &str) -> Result<i64, rusqlite::Error> {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
}

pub(super) fn has_table(conn: &Connection, table: &str) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![table],
        |row| row.get(0),
    )
}

pub(super) fn has_column(
    conn: &Connection,
    table: &str,
    column: &str,
) -> Result<bool, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let found = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .any(|name| name.as_deref() == Ok(column));
    Ok(found)
}
