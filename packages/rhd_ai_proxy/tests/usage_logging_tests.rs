//! End-to-end tests for what a reply says about itself: with `proxy.logging`
//! on, the reply's `model` and `usage` land in the `requests` row — and the
//! proxy asks for none of it, i.e. it never adds `usage` or `stream_options`
//! to the request it forwards.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::Response;
use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use rhd_ai_proxy::config::{Logging, Proxy as ProxyConfig, Target};
use rhd_ai_proxy::proxy::{build_router, ProxyState};

// ─── Upstream ───

/// Answers every request with the reply it was spawned with — a JSON body, or
/// `{"stream": true, "frames": [...]}` for an SSE stream of those chunks — and
/// keeps the request bodies as received.
#[derive(Clone)]
struct ScriptedUpstream {
    reply: Arc<Mutex<Value>>,
    received: Arc<Mutex<Vec<Value>>>,
}

async fn scripted(State(upstream): State<ScriptedUpstream>, request: Request) -> Response {
    let body = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    upstream.received.lock().await.push(body);
    let reply = upstream.reply.lock().await.clone();
    let (content_type, bytes) = if reply["stream"].as_bool().unwrap_or(false) {
        let frames = reply["frames"]
            .as_array()
            .unwrap()
            .iter()
            .map(|frame| format!("data: {frame}\n\n"))
            .chain(std::iter::once("data: [DONE]\n\n".to_string()))
            .collect::<String>();
        ("text/event-stream", frames.into_bytes())
    } else {
        ("application/json", serde_json::to_vec(&reply).unwrap())
    };
    Response::builder()
        .header("content-type", content_type)
        .body(Body::from(bytes))
        .unwrap()
}

/// A chunk of an OpenAI-style stream.
fn chunk(delta: Value) -> Value {
    json!({"id": "chatcmpl-1", "model": "gpt-4o-2024-08-06", "choices": [{"index": 0, "delta": delta}]})
}

/// The final chunk `stream_options.include_usage` asks for: no choices, the usage.
fn usage_chunk(usage: Value) -> Value {
    json!({"id": "chatcmpl-1", "model": "gpt-4o-2024-08-06", "choices": [], "usage": usage})
}

/// An OpenAI-style usage with OpenRouter's `cost`, in USD.
fn usage() -> Value {
    json!({"prompt_tokens": 12, "completion_tokens": 3, "total_tokens": 15, "cost": 0.000042})
}

// ─── Helpers ───

async fn spawn_upstream(reply: Value) -> (SocketAddr, ScriptedUpstream) {
    let upstream = ScriptedUpstream {
        reply: Arc::new(Mutex::new(reply)),
        received: Arc::new(Mutex::new(Vec::new())),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = axum::Router::new()
        .fallback(scripted)
        .with_state(upstream.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (addr, upstream)
}

fn temp_logging_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("rhd_ai_proxy_usage_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

async fn spawn_proxy(addr: SocketAddr, logging_dir: PathBuf) -> (u16, PathBuf) {
    let db_path = logging_dir.join("chats.sqlite3");
    let config = ProxyConfig {
        port: 0,
        target: Target {
            path: format!("http://{addr}/raw/openrouter/v1"),
            api_key: None,
        },
        models: HashMap::new(),
        retry: None,
        logging: Some(Logging { path: logging_dir }),
        max_concurrent_requests: None,
        rate_limit: None,
        decisions: None,
    };
    let state = Arc::new(ProxyState::new(&config).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    (port, db_path)
}

/// Polls the database until the one request of the test is over: answered,
/// or failed proxy-side (which leaves `status` NULL and sets `error`).
async fn completed_row(db_path: &Path) -> Connection {
    for _ in 0..200 {
        if let Ok(conn) = Connection::open(db_path) {
            let done: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM requests
                     WHERE status IS NOT NULL OR error IS NOT NULL",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or(0);
            if done == 1 {
                return conn;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the request was never completed in {db_path:?}");
}

/// `response_model` and `usage` of the one logged request.
fn reply_columns(conn: &Connection) -> (Option<String>, Option<String>) {
    conn.query_row("SELECT response_model, usage FROM requests", [], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })
    .unwrap()
}

/// POSTs `body` to the completions endpoint and returns the response text.
async fn post(port: u16, body: &Value) -> String {
    let response = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    response.text().await.unwrap()
}

/// The one request body the upstream received.
async fn forwarded(upstream: &ScriptedUpstream) -> Value {
    upstream.received.lock().await[0].clone()
}

/// A completions request for `gpt-4o`, streaming or not.
fn request(stream: bool) -> Value {
    let mut body = json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "hello"}]
    });
    if stream {
        body["stream"] = json!(true);
    }
    body
}

// ─── Tests ───

#[tokio::test]
async fn logs_the_model_and_usage_of_a_non_streaming_reply() {
    let reply = json!({
        "model": "gpt-4o-2024-08-06",
        "usage": usage(),
        "choices": [{"message": {"role": "assistant", "content": "Hi"}}]
    });
    let (addr, upstream) = spawn_upstream(reply).await;
    let dir = temp_logging_dir("non_stream");
    let (port, db_path) = spawn_proxy(addr, dir.clone()).await;

    assert!(post(port, &request(false)).await.contains("Hi"));

    let conn = completed_row(&db_path).await;
    // The requested model stays; the reply's dated model and usage come next to it.
    let requested: Option<String> = conn
        .query_row("SELECT model FROM requests", [], |row| row.get(0))
        .unwrap();
    assert_eq!(requested.as_deref(), Some("gpt-4o"));
    assert_eq!(
        reply_columns(&conn),
        (
            Some("gpt-4o-2024-08-06".to_string()),
            Some(usage().to_string())
        )
    );
    // The forwarded body is the client's: nothing was asked on its behalf.
    assert_eq!(forwarded(&upstream).await, request(false));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn logs_the_usage_of_a_stream_the_client_asked_usage_for() {
    let reply = json!({"stream": true, "frames": [
        chunk(json!({"role": "assistant", "content": "Hel"})),
        chunk(json!({"content": "lo"})),
        chunk(json!({})),
        usage_chunk(usage())
    ]});
    let (addr, upstream) = spawn_upstream(reply).await;
    let dir = temp_logging_dir("stream_with_usage");
    let (port, db_path) = spawn_proxy(addr, dir.clone()).await;

    let mut asked = request(true);
    asked["stream_options"] = json!({"include_usage": true});
    assert!(post(port, &asked).await.contains("data: [DONE]"));

    let conn = completed_row(&db_path).await;
    assert_eq!(
        reply_columns(&conn),
        (
            Some("gpt-4o-2024-08-06".to_string()),
            Some(usage().to_string())
        )
    );
    let response_meta: Option<String> = conn
        .query_row("SELECT response_meta FROM requests", [], |row| row.get(0))
        .unwrap();
    let meta_val: Value = serde_json::from_str(&response_meta.unwrap()).unwrap();
    assert_eq!(meta_val["id"], "chatcmpl-1");
    assert_eq!(
        forwarded(&upstream).await,
        asked,
        "the client's options, as sent"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_stream_nobody_asked_usage_for_is_forwarded_unchanged_and_logs_no_usage() {
    let reply = json!({"stream": true, "frames": [
        chunk(json!({"role": "assistant", "content": "Hel"})),
        chunk(json!({"content": "lo"})),
        chunk(json!({}))
    ]});
    let (addr, upstream) = spawn_upstream(reply).await;
    let dir = temp_logging_dir("stream_without_usage");
    let (port, db_path) = spawn_proxy(addr, dir.clone()).await;

    let received = post(port, &request(true)).await;
    assert!(!received.contains("usage"));

    let conn = completed_row(&db_path).await;
    let (response_model, usage) = reply_columns(&conn);
    assert_eq!(response_model.as_deref(), Some("gpt-4o-2024-08-06"));
    assert_eq!(usage, None, "no usage chunk, nothing to store");
    // The proxy did not ask the upstream for usage on the client's behalf.
    assert_eq!(forwarded(&upstream).await, request(true));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_failed_exchange_logs_no_model_and_no_usage() {
    // Nothing listens: the upstream connect error fails the exchange.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let dir = temp_logging_dir("failed");
    let (port, db_path) = spawn_proxy(addr, dir.clone()).await;

    let response = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_GATEWAY);

    let conn = completed_row(&db_path).await;
    assert_eq!(reply_columns(&conn), (None, None));

    let _ = std::fs::remove_dir_all(&dir);
}
