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
    // Re-open applies schema idempotently.
    LoggingDb::open(&dir).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn record_request_lifecycle_inserts_then_completes() {
    let dir = temp_dir("lifecycle");
    let db = LoggingDb::open(&dir).unwrap();

    let history = messages(&["hello"]);
    let outcome = db
        .record_request(&new_request(Some("gpt-4o"), b"original-bytes"), &history)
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
        let body: Vec<u8> = conn
            .query_row(
                "SELECT request_body FROM raw WHERE request_id = ?1",
                params![outcome.request_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(body, b"original-bytes");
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
        },
    )
    .unwrap();

    {
        let conn = db.conn_for_tests();
        let (status, duration, assembled, response): (i64, i64, String, Vec<u8>) = conn
            .query_row(
                "SELECT status, duration_ms, response_assembled,
                        (SELECT response_body FROM raw WHERE request_id = requests.id)
                 FROM requests WHERE id = ?1",
                params![outcome.request_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(status, 200);
        assert_eq!(duration, 42);
        assert!(assembled.contains("assistant"));
        assert_eq!(response, b"response-bytes");
        // The reply's model and usage landed in their own columns.
        let (response_model, usage): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT response_model, usage FROM requests WHERE id = ?1",
                params![outcome.request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(response_model.as_deref(), Some("gpt-4o-2024-08-06"));
        assert_eq!(
            usage.as_deref(),
            Some(r#"{"prompt_tokens":12,"completion_tokens":3,"total_tokens":15}"#)
        );
        // The assembled response became a response-sourced message row.
        let (role, source, message_json): (String, String, String) = conn
            .query_row(
                "SELECT role, source, message_json FROM messages
                 WHERE chat_id = ?1 AND seq = 2",
                params![outcome.chat_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(role, "assistant");
        assert_eq!(source, "response");
        assert!(!message_json.contains("finish_reason"));
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multiple_handles_share_one_database() {
    // Two handles on the same file model two proxy processes: writes from one
    // are visible to the other, and interleaved writes queue instead of failing.
    let dir = temp_dir("shared");
    let first = LoggingDb::open(&dir).unwrap();
    let second = LoggingDb::open(&dir).unwrap();

    let history = messages(&["shared chat"]);
    let outcome = first
        .record_request(&new_request(Some("gpt-4o"), b"body"), &history)
        .unwrap();

    // The other handle continues the same chat.
    let mut extended = history.clone();
    extended.push(json!({"role": "user", "content": "more"}));
    let continuation = second
        .record_request(&new_request(Some("gpt-4o"), b"body2"), &extended)
        .unwrap();
    assert_eq!(
        continuation.classification,
        Classification::Continuation {
            chat_id: outcome.chat_id
        }
    );

    // And the first handle completes it.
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
                // No reply metadata: both columns stay NULL.
                response_model: None,
                usage: None,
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

    let _ = std::fs::remove_dir_all(&dir);
}
