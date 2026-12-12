//! Unit tests for [`crate::logging::db`] — extracted from db.rs to keep
//! source files under the 400-line limit.

use super::*;
use crate::logging::schema::SCHEMA_VERSION;
use serde_json::json;
use std::path::PathBuf;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhd_ai_proxy_db_test_{name}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn new_request(model: Option<&str>, body: &[u8]) -> NewRequest {
    NewRequest {
        ts: now_rfc3339(),
        method: "POST".to_string(),
        path: "/v1/chat/completions".to_string(),
        model: model.map(str::to_string),
        stream: false,
        request_body: body.to_vec(),
    }
}

fn messages(turns: &[&str]) -> Vec<serde_json::Value> {
    let mut messages = vec![json!({"role": "system", "content": "sys"})];
    for turn in turns {
        messages.push(json!({"role": "user", "content": turn}));
    }
    messages
}

#[test]
fn open_creates_versioned_database_and_is_idempotent() {
    let dir = temp_dir("open");
    LoggingDb::open(&dir).unwrap();
    let version: i64 = Connection::open(dir.join(DB_FILE_NAME))
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    LoggingDb::open(&dir).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn record_request_lifecycle_inserts_then_completes() {
    let dir = temp_dir("lifecycle");
    let db = LoggingDb::open(&dir).unwrap();

    let history = messages(&["hello"]);
    let raw_body = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": history,
    }))
    .unwrap();
    let outcome = db
        .record_request(&new_request(Some("gpt-4o"), &raw_body), &history)
        .unwrap();
    assert!(matches!(
        outcome.classification,
        Classification::NewChat { .. }
    ));

    {
        let conn = db.conn_for_tests();
        let (status, error): (Option<i64>, Option<String>) = conn
            .query_row(
                "SELECT status, error FROM requests WHERE id = ?1",
                params![outcome.request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(status, None);
        assert_eq!(error, None);
        assert_eq!(read_raw_request_body(&conn, outcome.request_id).unwrap(), raw_body);
        assert_eq!(read_raw_response_body(&conn, outcome.request_id).unwrap(), None);
        let history_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE chat_id = ?1",
                params![outcome.chat_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(history_rows, 2);
    }

    db.complete_request(
        outcome.request_id,
        2,
        &RequestCompletion {
            status: Some(200),
            duration_ms: 42,
            error: None,
            response_body: b"response-bytes".to_vec(),
            response_assembled: Some(
                r#"{"role":"assistant","content":"hi","finish_reason":"stop"}"#.to_string(),
            ),
            response_model: Some("gpt-4o-2024-08-06".to_string()),
            usage: Some(
                r#"{"prompt_tokens":12,"completion_tokens":3,"total_tokens":15}"#.to_string(),
            ),
            response_meta: Some(r#"{"id":"chatcmpl-1","choice":{"finish_reason":"stop"}}"#.to_string()),
        },
    )
    .unwrap();

    {
        let conn = db.conn_for_tests();
        let (status, duration, response_model, usage, response_meta): (
            i64,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = conn
            .query_row(
                "SELECT status, duration_ms, response_model, usage, response_meta
                 FROM requests WHERE id = ?1",
                params![outcome.request_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .unwrap();
        assert_eq!(status, 200);
        assert_eq!(duration, 42);
        assert_eq!(response_model.as_deref(), Some("gpt-4o-2024-08-06"));
        assert_eq!(
            usage.as_deref(),
            Some(r#"{"prompt_tokens":12,"completion_tokens":3,"total_tokens":15}"#)
        );
        assert_eq!(
            response_meta.as_deref(),
            Some(r#"{"id":"chatcmpl-1","choice":{"finish_reason":"stop"}}"#)
        );
        let assembled = read_response_assembled(&conn, outcome.request_id)
            .unwrap()
            .unwrap();
        assert!(assembled.contains("assistant"));
        assert_eq!(
            read_raw_response_body(&conn, outcome.request_id).unwrap(),
            Some(b"response-bytes".to_vec())
        );

        // The assembled response became a response-sourced message row sharing
        // the exact same blob as `requests.response_assembled_blob_id`.
        let (role, source, msg_blob_id, req_blob_id): (String, String, i64, i64) = conn
            .query_row(
                "SELECT m.role, m.source, m.blob_id, r.response_assembled_blob_id
                 FROM messages m JOIN requests r ON r.id = m.request_id
                 WHERE m.chat_id = ?1 AND m.seq = 2",
                params![outcome.chat_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(role, "assistant");
        assert_eq!(source, "response");
        assert_eq!(msg_blob_id, req_blob_id);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn non_json_raw_body_falls_back_verbatim_and_round_trips() {
    let dir = temp_dir("raw_fallback");
    let db = LoggingDb::open(&dir).unwrap();
    let history = messages(&["hello"]);
    let outcome = db
        .record_request(&new_request(Some("gpt-4o"), b"original-bytes"), &history)
        .unwrap();
    let conn = db.conn_for_tests();
    assert_eq!(
        read_raw_request_body(&conn, outcome.request_id).unwrap(),
        b"original-bytes"
    );
    drop(conn);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multiple_handles_share_one_database() {
    let dir = temp_dir("shared");
    let first = LoggingDb::open(&dir).unwrap();
    let second = LoggingDb::open(&dir).unwrap();

    let history = messages(&["shared chat"]);
    let body1 = serde_json::to_vec(&json!({"model": "gpt-4o", "messages": history})).unwrap();
    let outcome = first
        .record_request(&new_request(Some("gpt-4o"), &body1), &history)
        .unwrap();

    let mut extended = history.clone();
    extended.push(json!({"role": "user", "content": "more"}));
    let body2 = serde_json::to_vec(&json!({"model": "gpt-4o", "messages": extended})).unwrap();
    let continuation = second
        .record_request(&new_request(Some("gpt-4o"), &body2), &extended)
        .unwrap();
    assert_eq!(
        continuation.classification,
        Classification::Continuation {
            chat_id: outcome.chat_id
        }
    );

    first
        .complete_request(
            continuation.request_id,
            3,
            &RequestCompletion {
                status: Some(200),
                duration_ms: 1,
                error: None,
                response_body: b"ok".to_vec(),
                response_assembled: None,
                response_model: None,
                usage: None,
                response_meta: None,
            },
        )
        .unwrap();

    let conn = Connection::open(dir.join(DB_FILE_NAME)).unwrap();
    let status: i64 = conn
        .query_row(
            "SELECT status FROM requests WHERE id = ?1",
            params![continuation.request_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(status, 200);
    // Shared prefix messages were stored only once in `blobs`: 3 unique messages total.
    let blob_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM blobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(blob_count, 3);

    let _ = std::fs::remove_dir_all(&dir);
}
