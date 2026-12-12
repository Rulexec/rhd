//! Integration tests for logging of exchanges that did not go to plan — the
//! proxy failed, timed out or retried — and for the schema-version guard.
//!
//! Siblings: `logging_tests.rs`, `logging_classification_tests.rs`,
//! `logging_tools_tests.rs`.

mod logging_support;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::Response;
use axum::Router;
use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use rhd_ai_proxy::config::Retry;
use rhd_ai_proxy::logging::{read_raw_request_body, read_raw_response_body, LoggingDb, LoggingError};
use logging_support::*;

#[tokio::test]
async fn records_upstream_send_failure() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr: SocketAddr = listener.local_addr().unwrap();
    drop(listener);
    let dir = temp_logging_dir("send_failure");
    let (port, db_path) =
        spawn_proxy(format!("http://{dead_addr}/v1"), HashMap::new(), dir.clone()).await;

    let body = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]});
    let response = post_json(port, "/v1/chat/completions", &serde_json::to_vec(&body).unwrap())
        .await;
    assert_eq!(response.status(), axum::http::StatusCode::BAD_GATEWAY);

    let conn = wait_for(&db_path, |conn| {
        scalar_i64(conn, "SELECT COUNT(*) FROM requests WHERE error IS NOT NULL") == 1
    })
    .await;
    let (request_id, status, error): (i64, Option<i64>, String) = conn
        .query_row(
            "SELECT id, status, error FROM requests",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let raw_response = read_raw_response_body(&conn, request_id).unwrap();
    assert_eq!(status, None);
    assert!(error.contains("upstream request failed"));
    assert_eq!(raw_response, Some(Vec::<u8>::new()));
    // The chat and the harness's request were still recorded.
    assert_eq!(scalar_i64(&conn, "SELECT COUNT(*) FROM chats"), 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn records_timeout_exhaustion_failure() {
    // Retry configured, upstream never responds: every attempt times out, the
    // client gets 504, and the log row records the timeout with attempt count.
    async fn hanging_handler() -> Response {
        std::future::pending::<()>().await;
        unreachable!("hanging upstream never responds");
    }
    let addr = spawn_upstream(Router::new().fallback(hanging_handler)).await;
    let dir = temp_logging_dir("timeout_failure");
    let (port, db_path) = spawn_proxy_with_retry(
        target_base(addr),
        HashMap::new(),
        Some(Retry {
            response_timeout_secs: 1,
            max_attempts: 2,
            continue_on_retry: true,
        }),
        dir.clone(),
    )
    .await;

    let body = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]});
    let response = post_json(port, "/v1/chat/completions", &serde_json::to_vec(&body).unwrap())
        .await;
    assert_eq!(response.status(), axum::http::StatusCode::GATEWAY_TIMEOUT);

    let conn = wait_for(&db_path, |conn| {
        scalar_i64(conn, "SELECT COUNT(*) FROM requests WHERE error IS NOT NULL") == 1
    })
    .await;
    let (status, error): (Option<i64>, String) = conn
        .query_row("SELECT status, error FROM requests", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(status, None);
    assert!(
        error.contains("upstream response timeout"),
        "error should mention the timeout: {error}"
    );
    assert!(
        error.contains("2 attempts"),
        "error should mention attempt count: {error}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn continue_nudge_never_logged() {
    // Timeout retry with the default continueOnRetry: the retry body sent
    // upstream carries the "Continue" nudge, but the logging database must
    // record only what the client sent — and a follow-up continuation must
    // still classify into the same chat.
    #[derive(Clone)]
    struct HangOnceUpstream {
        seen: Arc<AtomicU32>,
        received: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    async fn hang_once_handler(
        State(upstream): State<HangOnceUpstream>,
        request: Request,
    ) -> Response {
        let body = axum::body::to_bytes(request.into_body(), usize::MAX)
            .await
            .unwrap();
        upstream.received.lock().await.push(body.to_vec());
        let seen = upstream.seen.fetch_add(1, Ordering::SeqCst) + 1;
        if seen == 1 {
            std::future::pending::<()>().await;
            unreachable!("first upstream request never responds");
        }
        chat_completion_response()
    }

    let upstream = HangOnceUpstream {
        seen: Arc::new(AtomicU32::new(0)),
        received: Arc::new(Mutex::new(Vec::new())),
    };
    let addr = spawn_upstream(
        Router::new().fallback(hang_once_handler).with_state(upstream.clone()),
    )
    .await;
    let dir = temp_logging_dir("continue_nudge");
    let (port, db_path) = spawn_proxy_with_retry(
        target_base(addr),
        HashMap::new(),
        Some(Retry {
            response_timeout_secs: 1,
            max_attempts: 3,
            continue_on_retry: true,
        }),
        dir.clone(),
    )
    .await;

    let history = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]});
    let original = serde_json::to_vec(&history).unwrap();
    let response = post_json(port, "/v1/chat/completions", &original).await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let _ = response.text().await.unwrap();

    // The retry sent upstream really carries the nudge...
    let received = upstream.received.lock().await.clone();
    assert_eq!(received.len(), 2, "attempt 1 hung, attempt 2 answered");
    let retried: Value = serde_json::from_slice(&received[1]).unwrap();
    assert_eq!(
        retried["messages"].as_array().unwrap().last().unwrap(),
        &json!({"role": "user", "content": "Continue"})
    );

    // ...but the log row stores exactly what the client sent.
    let conn = wait_for(&db_path, |conn| {
        scalar_i64(conn, "SELECT COUNT(*) FROM requests WHERE status IS NOT NULL") == 1
    })
    .await;
    let request_id: i64 = conn
        .query_row("SELECT id FROM requests LIMIT 1", [], |row| row.get(0))
        .unwrap();
    let stored = read_raw_request_body(&conn, request_id).unwrap();
    assert_eq!(stored, original);

    // Messages: the original history plus the assembled response — no Continue row.
    let rows: Vec<(i64, String, String)> = conn
        .prepare("SELECT seq, role, source FROM messages ORDER BY seq")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        vec![
            (0, "user".to_string(), "history".to_string()),
            (1, "assistant".to_string(), "response".to_string()),
        ]
    );

    // A follow-up continuation still joins the same chat (frontier intact).
    let continuation = json!({
        "model": "gpt-4o",
        "messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": "Hello from model"},
            {"role": "user", "content": "again"}
        ]
    });
    let response = post_json(
        port,
        "/v1/chat/completions",
        &serde_json::to_vec(&continuation).unwrap(),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let _ = response.text().await.unwrap();

    let conn = wait_for(&db_path, |conn| {
        scalar_i64(conn, "SELECT COUNT(*) FROM requests WHERE status IS NOT NULL") == 2
    })
    .await;
    assert_eq!(
        scalar_i64(&conn, "SELECT COUNT(*) FROM chats"),
        1,
        "continuation must join the original chat, not fork a new one"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ─── Schema lifecycle ───

#[test]
fn old_schema_database_fails_fast() {
    let dir = temp_logging_dir("old_schema");
    std::fs::create_dir_all(&dir).unwrap();
    let conn = Connection::open(dir.join("chats.sqlite3")).unwrap();
    // Minimal v1-era shape: chats table, no user_version stamp.
    conn.execute_batch(
        "CREATE TABLE chats (id INTEGER PRIMARY KEY, title TEXT NOT NULL, model TEXT,
                             created_at TEXT NOT NULL, updated_at TEXT NOT NULL);",
    )
    .unwrap();
    drop(conn);

    match LoggingDb::open(&dir) {
        Err(LoggingError::IncompatibleSchema { path, found, .. }) => {
            assert!(path.ends_with("chats.sqlite3"));
            assert_eq!(found, 0);
        }
        Err(other) => panic!("expected IncompatibleSchema, got {other}"),
        Ok(_) => panic!("expected IncompatibleSchema, open succeeded"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
