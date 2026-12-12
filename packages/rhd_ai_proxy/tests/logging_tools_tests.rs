//! Integration tests for tool calls and tool results in the logging `messages`
//! table (schema v5: payloads live in `blobs`).
//!
//! Siblings: `logging_tests.rs`, `logging_failure_tests.rs`,
//! `logging_classification_tests.rs`.

mod logging_support;

use std::collections::HashMap;

use axum::Router;
use serde_json::{json, Value};

use rhd_ai_proxy::logging::get_blob;
use logging_support::*;

#[tokio::test]
async fn tool_calls_and_results_persisted_to_messages() {
    let dir = temp_logging_dir("tool_calls");
    let addr = spawn_upstream(Router::new().fallback(chat_tool_sse_handler)).await;
    let (port, db_path) = spawn_proxy(target_base(addr), HashMap::new(), dir.clone()).await;

    // First request: the model streams a tool call.
    let first = json!({"model": "gpt-4o", "stream": true, "messages": [
        {"role": "user", "content": "weather in Oslo?"}
    ]});
    let response = post_json(port, "/v1/chat/completions", &serde_json::to_vec(&first).unwrap())
        .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let _ = response.text().await.unwrap();

    let conn = wait_for(&db_path, |conn| {
        scalar_i64(
            conn,
            "SELECT COUNT(*) FROM messages WHERE source = 'response'",
        ) == 1
    })
    .await;

    // The assembled tool call is stored in the message's blob.
    let (role, blob_id, source): (String, i64, String) = conn
        .query_row(
            "SELECT role, blob_id, source FROM messages WHERE seq = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(role, "assistant");
    assert_eq!(source, "response");
    let msg1: Value = serde_json::from_slice(&get_blob(&conn, blob_id).unwrap()).unwrap();
    let tool_calls = msg1["tool_calls"].as_array().unwrap();
    assert_eq!(tool_calls[0]["id"], "call_1");
    assert_eq!(tool_calls[0]["function"]["name"], "get_weather");
    assert_eq!(
        tool_calls[0]["function"]["arguments"],
        serde_json::json!({"city": "Oslo"}).to_string()
    );

    // Second request: the harness re-delivers the assistant tool call and the result.
    let second = json!({"model": "gpt-4o", "stream": true, "messages": [
        {"role": "user", "content": "weather in Oslo?"},
        {"role": "assistant", "content": null, "tool_calls": [
            {"id": "call_1", "type": "function",
             "function": {"name": "get_weather", "arguments": "{\"city\":\"Oslo\"}"}}
        ]},
        {"role": "tool", "tool_call_id": "call_1", "content": "{\"temp\": 20}"}
    ]});
    let response = post_json(port, "/v1/chat/completions", &serde_json::to_vec(&second).unwrap())
        .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let _ = response.text().await.unwrap();

    let conn = wait_for(&db_path, |conn| {
        scalar_i64(conn, "SELECT COUNT(*) FROM messages WHERE role = 'tool'") == 1
    })
    .await;

    let (role, blob_id, tool_call_id, source): (String, i64, String, String) = conn
        .query_row(
            "SELECT role, blob_id, tool_call_id, source FROM messages WHERE seq = 2",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(role, "tool");
    let msg2: Value = serde_json::from_slice(&get_blob(&conn, blob_id).unwrap()).unwrap();
    assert_eq!(msg2["content"], "{\"temp\": 20}");
    assert_eq!(tool_call_id, "call_1");
    assert_eq!(source, "history");

    // The re-delivered assistant turn matched the stored response row (canonical_hash
    // strips finish_reason), so it was not rewritten.
    let source: String = conn
        .query_row("SELECT source FROM messages WHERE seq = 1", [], |row| row.get(0))
        .unwrap();
    assert_eq!(source, "response");

    let _ = std::fs::remove_dir_all(&dir);
}
