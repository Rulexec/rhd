//! Integration tests for optional chat logging (`proxy.logging`): what a logged
//! exchange stores, and what it must leave out.
//!
//! Siblings: `logging_failure_tests.rs` (failed exchanges, schema lifecycle),
//! `logging_classification_tests.rs` (chat grouping) and `logging_tools_tests.rs`.

mod logging_support;

use std::collections::HashMap;
use std::time::Duration;

use axum::Router;
use rusqlite::Connection;
use serde_json::{json, Value};

use rhd_ai_proxy::logging::{
    read_raw_request_body, read_raw_response_body, read_response_assembled,
};
use logging_support::*;

#[tokio::test]
async fn logs_non_stream_request_with_raw_bodies_and_assembled_message() {
    let dir = temp_logging_dir("non_stream");
    let addr = spawn_upstream(chat_json_router(chat_upstream())).await;
    let (port, db_path) =
        spawn_proxy(target_base(addr), HashMap::new(), dir.clone()).await;

    let body = json!({
        "model": "gpt-4o",
        "messages": [
            {"role": "system", "content": "be brief"},
            {"role": "user", "content": "hello world"}
        ]
    });
    let original = serde_json::to_vec(&body).unwrap();
    let response = post_json(port, "/v1/chat/completions", &original).await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    // Consume the body: completion is persisted when the response stream ends.
    assert!(response.text().await.unwrap().contains("Hello from model"));

    let conn = wait_for(&db_path, |conn| {
        scalar_i64(conn, "SELECT COUNT(*) FROM requests WHERE status IS NOT NULL") == 1
    })
    .await;

    assert_eq!(scalar_i64(&conn, "SELECT COUNT(*) FROM chats"), 1);
    let (title, model): (String, String) = conn
        .query_row("SELECT title, model FROM chats", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(title, "hello world");
    assert_eq!(model, "gpt-4o");

    let (request_id, status, stream, duration): (i64, i64, i64, Option<i64>) = conn
        .query_row(
            "SELECT id, status, stream, duration_ms FROM requests",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(stream, 0);
    assert!(duration.is_some());
    let assembled = read_response_assembled(&conn, request_id).unwrap().unwrap();
    let assembled: Value = serde_json::from_str(&assembled).unwrap();
    assert_eq!(assembled["content"], "Hello from model");

    let stored_request = read_raw_request_body(&conn, request_id).unwrap();
    let stored_response = read_raw_response_body(&conn, request_id).unwrap().unwrap();
    assert_eq!(stored_request, original);
    assert_eq!(stored_response, serde_json::to_vec(&json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "Hello from model"},
            "finish_reason": "stop"
        }]
    })).unwrap());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn captures_streaming_response_after_stream_end() {
    let dir = temp_logging_dir("streaming");
    let addr = spawn_upstream(Router::new().fallback(chat_sse_handler)).await;
    let (port, db_path) =
        spawn_proxy(target_base(addr), HashMap::new(), dir.clone()).await;

    let body = json!({
        "model": "gpt-4o",
        "stream": true,
        "messages": [{"role": "user", "content": "hi"}]
    });
    let response = post_json(port, "/v1/chat/completions", &serde_json::to_vec(&body).unwrap())
        .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let text = response.text().await.unwrap();
    assert_eq!(text, SSE_BODY);

    let conn = wait_for(&db_path, |conn| {
        scalar_i64(conn, "SELECT COUNT(*) FROM requests WHERE status IS NOT NULL") == 1
    })
    .await;

    let (request_id, status, stream): (i64, i64, i64) = conn
        .query_row(
            "SELECT id, status, stream FROM requests",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(stream, 1);
    let raw = read_raw_response_body(&conn, request_id).unwrap().unwrap();
    assert_eq!(raw, SSE_BODY.as_bytes());
    let assembled = read_response_assembled(&conn, request_id).unwrap().unwrap();
    let assembled: Value = serde_json::from_str(&assembled).unwrap();
    assert_eq!(assembled["role"], "assistant");
    assert_eq!(assembled["content"], "Hello");
    assert_eq!(assembled["finish_reason"], "stop");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn stores_original_body_before_injection() {
    let dir = temp_logging_dir("pre_injection");
    let upstream = chat_upstream();
    let addr = spawn_upstream(chat_json_router(upstream.clone())).await;
    let models = HashMap::from([(
        "gpt-4o".to_string(),
        model_config(json!({"provider": {"sort": "throughput"}})),
    )]);
    let (port, db_path) = spawn_proxy(target_base(addr), models, dir.clone()).await;

    let body = json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "hi"}]
    });
    let original = serde_json::to_vec(&body).unwrap();
    let response = post_json(port, "/v1/chat/completions", &original).await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let _ = response.text().await.unwrap();

    // Upstream received the injected body...
    let forwarded = upstream.received.lock().await.take().unwrap();
    let forwarded: Value = serde_json::from_slice(&forwarded).unwrap();
    assert_eq!(forwarded["provider"]["sort"], "throughput");

    // ...while the log stores what the harness actually sent.
    let conn = wait_for(&db_path, |conn| {
        scalar_i64(conn, "SELECT COUNT(*) FROM requests WHERE status IS NOT NULL") == 1
    })
    .await;
    let request_id: i64 = conn
        .query_row("SELECT id FROM requests LIMIT 1", [], |row| row.get(0))
        .unwrap();
    let stored = read_raw_request_body(&conn, request_id).unwrap();
    assert_eq!(stored, original);
    let stored: Value = serde_json::from_slice(&stored).unwrap();
    assert!(stored.get("provider").is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn skips_non_completions_and_unparseable_requests() {
    let dir = temp_logging_dir("skips");
    let addr = spawn_upstream(chat_json_router(chat_upstream())).await;
    let (port, db_path) = spawn_proxy(target_base(addr), HashMap::new(), dir.clone()).await;

    let response = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);

    let response = post_json(port, "/v1/chat/completions", b"not json").await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);

    // Give async logging a chance to (incorrectly) record something.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let conn = Connection::open(&db_path).unwrap();
    assert_eq!(scalar_i64(&conn, "SELECT COUNT(*) FROM requests"), 0);
    assert_eq!(scalar_i64(&conn, "SELECT COUNT(*) FROM chats"), 0);

    let _ = std::fs::remove_dir_all(&dir);
}
