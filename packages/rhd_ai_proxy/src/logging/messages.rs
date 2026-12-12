//! Normalized message rows for logged chats (schema v5).
//!
//! The `messages` table mirrors each chat's conversation: request histories are
//! diff-appended (first-seen order) by comparing 32-byte `canonical_hash`
//! digests (instead of loading full JSON payloads), and completed responses
//! append the assembled assistant message. The request history is authoritative
//! — when a resent history disagrees with stored rows, everything from the
//! divergence point is replaced.
//!
//! Full message payloads live once in the shared `blobs` table (`blob_id`),
//! reused across `raw` request spans, `messages`, and `requests.response_assembled_blob_id`.

use rusqlite::{params, Connection};
use serde_json::Value;

use crate::logging::db::LoggingError;

/// Source of a message row: delivered inside a request history, or assembled from a
/// response.
const SOURCE_HISTORY: &str = "history";
const SOURCE_RESPONSE: &str = "response";

/// Canonical serialization used for comparison: sorted keys (workspace
/// `serde_json`) with top-level `finish_reason` removed so SSE-assembled and
/// history-delivered forms of the same turn compare equal.
pub fn comparable_canonical(message: &Value) -> String {
    let mut clone = message.clone();
    if let Value::Object(map) = &mut clone {
        map.remove("finish_reason");
    }
    serde_json::to_string(&clone).unwrap_or_default()
}

/// 32-byte `blake3` digest of [`comparable_canonical`]. Stored on `messages`
/// rows so `append_history` can diff-check a 300-turn chat without reading
/// message bodies from `blobs`.
pub fn canonical_hash(message: &Value) -> [u8; 32] {
    *blake3::hash(comparable_canonical(message).as_bytes()).as_bytes()
}

/// Lightweight scalar projections stored alongside `blob_id` on `messages`.
struct MessageMeta {
    role: String,
    tool_call_id: Option<String>,
    name: Option<String>,
}

fn extract_meta(message: &Value) -> MessageMeta {
    MessageMeta {
        role: message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string(),
        tool_call_id: message
            .get("tool_call_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        name: message
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

/// Diff-appends a request history to the chat's message sequence, reusing
/// `message_blob_ids` (one per element of `messages`) already stored in `blobs`.
pub fn append_history(
    conn: &Connection,
    chat_id: i64,
    request_id: i64,
    messages: &[Value],
    message_blob_ids: &[i64],
) -> Result<(), LoggingError> {
    debug_assert_eq!(messages.len(), message_blob_ids.len());
    let stored: Vec<Vec<u8>> = {
        let mut stmt = conn.prepare_cached(
            "SELECT canonical_hash FROM messages WHERE chat_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![chat_id], |row| row.get::<_, Vec<u8>>(0))?;
        rows.collect::<Result<_, _>>()?
    };

    let hashes: Vec<[u8; 32]> = messages.iter().map(canonical_hash).collect();

    let start = match hashes
        .iter()
        .enumerate()
        .find(|(index, hash)| stored.get(*index).map(Vec::as_slice) != Some(hash.as_slice()))
    {
        Some((start, _)) => start,
        None => return Ok(()),
    };

    if start < stored.len() {
        tracing::warn!(
            chat_id,
            seq = start,
            "request history diverges from stored messages; replacing from this position"
        );
        let mut stmt =
            conn.prepare_cached("DELETE FROM messages WHERE chat_id = ?1 AND seq >= ?2")?;
        stmt.execute(params![chat_id, start as i64])?;
    }
    for index in start..messages.len() {
        insert_message(
            conn,
            chat_id,
            request_id,
            index as i64,
            &messages[index],
            &hashes[index],
            message_blob_ids[index],
            SOURCE_HISTORY,
        )?;
    }
    Ok(())
}

/// Appends the assembled assistant message from a completed response at
/// sequence position `seq`, reusing `blob_id` already stored in `blobs`.
/// First writer wins (`ON CONFLICT (chat_id, seq) DO NOTHING`).
pub fn append_response(
    conn: &Connection,
    chat_id: i64,
    request_id: i64,
    seq: i64,
    message: &Value,
    blob_id: i64,
) -> Result<(), LoggingError> {
    let hash = canonical_hash(message);
    insert_message(
        conn,
        chat_id,
        request_id,
        seq,
        message,
        &hash,
        blob_id,
        SOURCE_RESPONSE,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_message(
    conn: &Connection,
    chat_id: i64,
    request_id: i64,
    seq: i64,
    message: &Value,
    hash: &[u8; 32],
    blob_id: i64,
    source: &str,
) -> Result<(), rusqlite::Error> {
    let meta = extract_meta(message);
    let mut stmt = conn.prepare_cached(
        "INSERT INTO messages
             (chat_id, seq, role, canonical_hash, blob_id, tool_call_id, name,
              source, request_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT (chat_id, seq) DO NOTHING",
    )?;
    stmt.execute(params![
        chat_id,
        seq,
        meta.role,
        hash.as_slice(),
        blob_id,
        meta.tool_call_id,
        meta.name,
        source,
        request_id
    ])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::blobs::{get_blob, put_blob};
    use serde_json::json;
    use std::path::PathBuf;

    struct TestDb {
        logging: crate::logging::db::LoggingDb,
        dir: PathBuf,
    }

    impl Drop for TestDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn db(name: &str) -> TestDb {
        let dir = std::env::temp_dir().join(format!(
            "rhd_ai_proxy_messages_{name}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let logging = crate::logging::db::LoggingDb::open(&dir).unwrap();
        {
            let conn = logging.conn_for_tests();
            let now = "2026-01-01T00:00:00+00:00";
            conn.execute(
                "INSERT INTO chats (id, title, model, created_at, updated_at)
                 VALUES (1, 'test', NULL, ?1, ?1)",
                params![now],
            )
            .unwrap();
            for request_id in [10i64, 11, 12] {
                conn.execute(
                    "INSERT INTO requests (id, chat_id, ts, method, path, stream)
                     VALUES (?1, 1, ?2, 'POST', '/v1/chat/completions', 0)",
                    params![request_id, now],
                )
                .unwrap();
            }
        }
        TestDb { logging, dir }
    }

    fn run(test: &TestDb, f: impl FnOnce(&Connection)) {
        let conn = test.logging.conn_for_tests();
        let tx = conn.unchecked_transaction().unwrap();
        f(&tx);
        tx.commit().unwrap();
    }

    fn put_all(conn: &Connection, msgs: &[Value]) -> Vec<i64> {
        msgs.iter()
            .map(|m| put_blob(conn, m.to_string().as_bytes()).unwrap())
            .collect()
    }

    fn rows(test: &TestDb, chat_id: i64) -> Vec<(i64, String, String)> {
        let conn = test.logging.conn_for_tests();
        let mut stmt = conn
            .prepare("SELECT seq, role, source FROM messages WHERE chat_id = ?1 ORDER BY seq")
            .unwrap();
        stmt.query_map(params![chat_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    fn history_2() -> Vec<Value> {
        vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "hi"}),
        ]
    }

    #[test]
    fn appends_only_new_trailing_messages() {
        let test = db("append");
        let h2 = history_2();
        run(&test, |conn| {
            let ids = put_all(conn, &h2);
            append_history(conn, 1, 10, &h2, &ids).unwrap();
        });
        assert_eq!(
            rows(&test, 1),
            vec![
                (0, "system".to_string(), "history".to_string()),
                (1, "user".to_string(), "history".to_string()),
            ]
        );

        let mut extended = h2;
        extended.push(json!({"role": "assistant", "content": "hello"}));
        run(&test, |conn| {
            let ids = put_all(conn, &extended);
            append_history(conn, 1, 11, &extended, &ids).unwrap();
        });
        let stored = rows(&test, 1);
        assert_eq!(stored.len(), 3);
        assert_eq!(stored[2], (2, "assistant".to_string(), "history".to_string()));

        // A pure resend changes nothing.
        run(&test, |conn| {
            let ids = put_all(conn, &extended);
            append_history(conn, 1, 12, &extended, &ids).unwrap();
        });
        assert_eq!(rows(&test, 1).len(), 3);
    }

    #[test]
    fn mismatched_history_truncates_and_replaces() {
        let test = db("truncate");
        let mut history = history_2();
        history.push(json!({"role": "assistant", "content": "original reply"}));
        run(&test, |conn| {
            let ids = put_all(conn, &history);
            append_history(conn, 1, 10, &history, &ids).unwrap();
        });

        let mut edited = history_2();
        edited.push(json!({"role": "assistant", "content": "edited reply"}));
        edited.push(json!({"role": "user", "content": "next"}));
        run(&test, |conn| {
            let ids = put_all(conn, &edited);
            append_history(conn, 1, 11, &edited, &ids).unwrap();
        });
        let stored = rows(&test, 1);
        assert_eq!(stored.len(), 4);
        let conn = test.logging.conn_for_tests();
        let blob_id: i64 = conn
            .query_row(
                "SELECT blob_id FROM messages WHERE chat_id = 1 AND seq = 2",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let text = String::from_utf8(get_blob(&conn, blob_id).unwrap()).unwrap();
        assert!(text.contains("edited reply"));
    }

    #[test]
    fn response_row_dedups_against_history_redelivery() {
        let test = db("dedup");
        let h2 = history_2();
        let response = json!({
            "role": "assistant", "content": "reply", "finish_reason": "stop"
        });
        run(&test, |conn| {
            let ids = put_all(conn, &h2);
            append_history(conn, 1, 10, &h2, &ids).unwrap();
            let resp_blob = put_blob(conn, response.to_string().as_bytes()).unwrap();
            append_response(conn, 1, 10, 2, &response, resp_blob).unwrap();
        });
        assert_eq!(rows(&test, 1)[2], (2, "assistant".to_string(), "response".to_string()));

        let mut next = h2;
        next.push(json!({"role": "assistant", "content": "reply"}));
        next.push(json!({"role": "user", "content": "next"}));
        run(&test, |conn| {
            let ids = put_all(conn, &next);
            append_history(conn, 1, 11, &next, &ids).unwrap();
        });
        let stored = rows(&test, 1);
        assert_eq!(stored.len(), 4);
        assert_eq!(stored[2].2, "response");
    }

    #[test]
    fn extracts_tool_call_id_and_name_and_stores_full_blob() {
        let test = db("tools");
        let history = vec![
            json!({"role": "user", "content": "weather?"}),
            json!({"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_1", "type": "function",
                 "function": {"name": "get_weather", "arguments": "{\"city\":\"Oslo\"}"}}
            ]}),
            json!({"role": "tool", "tool_call_id": "call_1", "name": "get_weather",
                   "content": "{\"temp\": 20}"}),
        ];
        run(&test, |conn| {
            let ids = put_all(conn, &history);
            append_history(conn, 1, 10, &history, &ids).unwrap();
        });

        let conn = test.logging.conn_for_tests();
        let (role, blob_id, tool_call_id, name): (String, i64, Option<String>, Option<String>) =
            conn.query_row(
                "SELECT role, blob_id, tool_call_id, name FROM messages WHERE chat_id = 1 AND seq = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(role, "assistant");
        assert_eq!((tool_call_id, name), (None, None));
        let parsed: Value = serde_json::from_slice(&get_blob(&conn, blob_id).unwrap()).unwrap();
        assert_eq!(parsed["tool_calls"][0]["function"]["name"], "get_weather");

        let (role, tool_call_id, name): (String, String, String) = conn
            .query_row(
                "SELECT role, tool_call_id, name FROM messages WHERE chat_id = 1 AND seq = 2",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(role, "tool");
        assert_eq!(tool_call_id, "call_1");
        assert_eq!(name, "get_weather");
    }
}
