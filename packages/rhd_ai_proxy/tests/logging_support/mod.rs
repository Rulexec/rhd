//! Shared upstreams and helpers for the `logging_*_tests` binaries.
//!
//! Each integration test file is its own crate, so every helper is `pub` and
//! unused ones in a given binary are expected.
#![allow(dead_code)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use axum::Router;
use bytes::Bytes;
use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use rhd_ai_proxy::config::{Logging, ModelConfig, Proxy as ProxyConfig, Retry, Target};
use rhd_ai_proxy::proxy::{build_router, ProxyState};

// ─── Upstreams ───

/// Captures the last request body and answers with a fixed chat completion.
#[derive(Clone)]
pub struct ChatUpstream {
    pub received: Arc<Mutex<Option<Vec<u8>>>>,
}

/// A `ChatUpstream` that has not received anything yet.
pub fn chat_upstream() -> ChatUpstream {
    ChatUpstream {
        received: Arc::new(Mutex::new(None)),
    }
}

/// A router whose fallback is [`chat_json_handler`] with `upstream` as state.
pub fn chat_json_router(upstream: ChatUpstream) -> Router {
    Router::new()
        .fallback(chat_json_handler)
        .with_state(upstream)
}

pub async fn chat_json_handler(State(upstream): State<ChatUpstream>, request: Request) -> Response {
    let body = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .unwrap();
    *upstream.received.lock().await = Some(body.to_vec());
    chat_completion_response()
}

pub fn chat_completion_response() -> Response {
    Json(json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "Hello from model"},
            "finish_reason": "stop"
        }]
    }))
    .into_response()
}

pub const SSE_BODY: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hel\"}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: [DONE]\n\n",
);

pub async fn chat_sse_handler() -> Response {
    let stream = async_stream::stream! {
        let (first, second) = SSE_BODY.split_at(SSE_BODY.find("lo").unwrap());
        yield Ok::<_, std::io::Error>(Bytes::from_static(first.as_bytes()));
        yield Ok(Bytes::from_static(second.as_bytes()));
    };
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

pub const TOOL_SSE_BODY: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"city\\\":\\\"Oslo\\\"}\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: [DONE]\n\n",
);

pub async fn chat_tool_sse_handler() -> Response {
    let stream = async_stream::stream! {
        yield Ok::<_, std::io::Error>(Bytes::from_static(TOOL_SSE_BODY.as_bytes()));
    };
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

// ─── Helpers ───

pub async fn spawn_upstream(router: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    addr
}

pub fn target_base(addr: SocketAddr) -> String {
    format!("http://{addr}/raw/openrouter/v1")
}

pub fn temp_logging_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhd_ai_proxy_logging_{name}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

pub async fn spawn_proxy(
    target_path: String,
    models: HashMap<String, ModelConfig>,
    logging_dir: PathBuf,
) -> (u16, PathBuf) {
    spawn_proxy_with_retry(target_path, models, None, logging_dir).await
}

pub async fn spawn_proxy_with_retry(
    target_path: String,
    models: HashMap<String, ModelConfig>,
    retry: Option<Retry>,
    logging_dir: PathBuf,
) -> (u16, PathBuf) {
    let db_path = logging_dir.join("chats.sqlite3");
    let config = ProxyConfig {
        port: 0,
        target: Target {
            path: target_path,
            api_key: None,
        },
        models,
        retry,
        logging: Some(Logging { path: logging_dir }),
        max_concurrent_requests: None,
        rate_limit: None,
        decisions: None,
    };
    let state = Arc::new(ProxyState::new(&config).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    (port, db_path)
}

pub fn model_config(extra_body: Value) -> ModelConfig {
    ModelConfig {
        extra_body: serde_json::from_value(extra_body).unwrap(),
    }
}

/// Polls the database until `cond` holds, returning the connection it held on.
pub async fn wait_for(db_path: &Path, cond: impl Fn(&Connection) -> bool) -> Connection {
    for _ in 0..200 {
        if let Ok(conn) = Connection::open(db_path) {
            if cond(&conn) {
                return conn;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("condition on {db_path:?} was never met");
}

pub fn scalar_i64(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

pub async fn post_json(port: u16, path: &str, body: &[u8]) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}{path}"))
        .header("content-type", "application/json")
        .body(body.to_vec())
        .send()
        .await
        .unwrap()
}

/// Sends `body` through the proxy and consumes the response, asserting `OK`.
pub async fn post_ok(port: u16, body: &Value) {
    let response = post_json(port, "/v1/chat/completions", &serde_json::to_vec(body).unwrap()).await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let _ = response.text().await.unwrap();
}
