//! Shared harness for the Decisions endpoint integration tests: a scripted
//! upstream with one route per scenario, and a proxy in front of it. Each
//! test binary uses a different subset of it.
#![allow(dead_code)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use rhd_ai_proxy::config::{Decisions, Logging, Proxy as ProxyConfig, Target};
use rhd_ai_proxy::logging::DB_FILE_NAME;
use rhd_ai_proxy::proxy::{build_router, ProxyState};

// Named by the tests when they build providers.
pub use rhd_ai_proxy::config::{ApiKey, DecisionProvider};

const PROVIDER_HEADER: &str = "x-ai-proxy-provider";
const ATTEMPTS_HEADER: &str = "x-ai-proxy-attempts";

/// The logging schema as version 2 wrote it: no `decision_requests` table,
/// and no reply metadata on `requests`. The upgrade tests shape an old
/// database with it.
pub const V2_SCHEMA: &str = "
CREATE TABLE chats (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, model TEXT,
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE prefix_hashes (
    hash BLOB PRIMARY KEY,
    chat_id INTEGER NOT NULL REFERENCES chats(id),
    len INTEGER NOT NULL);
CREATE INDEX idx_prefix_hashes_chat ON prefix_hashes(chat_id, len);
CREATE TABLE requests (
    id INTEGER PRIMARY KEY,
    chat_id INTEGER NOT NULL REFERENCES chats(id),
    ts TEXT NOT NULL, method TEXT NOT NULL, path TEXT NOT NULL, model TEXT,
    stream INTEGER NOT NULL DEFAULT 0, status INTEGER, duration_ms INTEGER, error TEXT,
    response_assembled TEXT);
CREATE TABLE raw (
    request_id INTEGER PRIMARY KEY REFERENCES requests(id),
    request_body BLOB NOT NULL,
    response_body BLOB);
CREATE TABLE messages (
    id INTEGER PRIMARY KEY,
    chat_id INTEGER NOT NULL REFERENCES chats(id),
    seq INTEGER NOT NULL,
    role TEXT NOT NULL,
    message_json TEXT NOT NULL,
    content TEXT,
    tool_calls TEXT,
    tool_call_id TEXT,
    name TEXT,
    source TEXT NOT NULL CHECK (source IN ('history', 'response')),
    request_id INTEGER NOT NULL REFERENCES requests(id),
    UNIQUE (chat_id, seq));
CREATE INDEX idx_requests_chat ON requests(chat_id, id);
";

/// The request the tests send: `model` plus the other documented fields, to
/// check that everything but `model` reaches the upstream unchanged.
pub fn request_body(model: &str) -> Value {
    json!({
        "model": model,
        "state": "I was charged twice for my subscription.",
        "questions": {
            "refund": {"type": "noul", "instructions": "Is a refund being asked for?"}
        },
        "session_id": "session-1",
        "user": "user-1"
    })
}

// ─── Scripted upstream ───

/// One request as the upstream received it.
#[derive(Clone, Debug)]
pub struct Captured {
    pub path: String,
    pub query: Option<String>,
    pub authorization: Option<String>,
    pub accept_encoding: Option<String>,
    pub body: Value,
}

#[derive(Clone, Default)]
pub struct Upstream {
    received: Arc<Mutex<Vec<Captured>>>,
}

impl Upstream {
    pub async fn received(&self) -> Vec<Captured> {
        self.received.lock().await.clone()
    }

    /// Paths of the requests received so far, in order.
    pub async fn paths(&self) -> Vec<String> {
        self.received()
            .await
            .into_iter()
            .map(|captured| captured.path)
            .collect()
    }
}

/// Routes: `/ok` answers; `/fail400`, `/fail429`, `/fail503` fail with a JSON
/// body; `/hang` never responds; `/invalid` is a `2xx` without `answers`;
/// `/envelope` and `/envelope-error` wrap the payload in `response`;
/// `/echo-auth` answers with the `Authorization` header it received.
async fn scripted(State(upstream): State<Upstream>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let raw = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let header_value = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    upstream.received.lock().await.push(Captured {
        path: parts.uri.path().to_string(),
        query: parts.uri.query().map(str::to_string),
        authorization: header_value("authorization"),
        accept_encoding: header_value("accept-encoding"),
        body: body.clone(),
    });
    let answer = json!({"refund": {"type": "noul", "noul": 0.8}});
    match parts.uri.path() {
        "/ok" => Json(json!({
            "id": "upstream-id",
            "provider": "upstream-provider",
            "model": body["model"],
            "answers": answer,
            "usage": {"input_tokens": 12}
        }))
        .into_response(),
        "/fail400" => (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "bad question"})),
        )
            .into_response(),
        "/fail429" => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error": {"message": "rate limited", "type": "rate_limit_error"}})),
        )
            .into_response(),
        "/fail503" => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": {"code": 503, "message": "upstream unavailable"}})),
        )
            .into_response(),
        "/hang" => {
            // Never respond; the proxy's timeout aborts the attempt.
            std::future::pending::<()>().await;
            unreachable!("hanging upstream request never responds")
        }
        "/invalid" => {
            Json(json!({"choices": [{"message": {"content": "not a decision"}}]})).into_response()
        }
        "/envelope" => {
            Json(json!({"response": {"answers": answer}, "elapsed_ms": 12})).into_response()
        }
        "/envelope-error" => (
            StatusCode::BAD_REQUEST,
            Json(json!({"response": {"detail": "invalid state"}})),
        )
            .into_response(),
        "/echo-auth" => {
            let token = header_value("authorization");
            Json(json!({"answers": {"auth": {"token": token}}})).into_response()
        }
        _ => Json(json!({"echo": "ok"})).into_response(),
    }
}

pub async fn spawn_upstream(upstream: Upstream) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let router = Router::new().fallback(scripted).with_state(upstream);
        axum::serve(listener, router).await.unwrap();
    });
    addr
}

/// Target base on the scripted upstream's origin, with a path of its own: an
/// origin-relative provider path must replace that path.
pub fn target_base(addr: SocketAddr) -> String {
    format!("http://{addr}/raw/openrouter/v1")
}

/// A URL nothing listens on: the listener is bound and then dropped.
pub async fn unreachable_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}/never")
}

// ─── Proxy ───

pub fn provider(name: &str, model: &str, path: &str) -> DecisionProvider {
    DecisionProvider {
        name: name.to_string(),
        model: model.to_string(),
        path: path.to_string(),
        api_key: None,
        unwrap: None,
    }
}

/// Endpoint on `/decisions` with the alias `any`; every attempt is bounded by
/// `timeout_secs`.
pub fn decisions(timeout_secs: u64, providers: Vec<DecisionProvider>) -> Decisions {
    Decisions {
        paths: vec!["/decisions".to_string()],
        any_model: "any".to_string(),
        response_timeout_secs: timeout_secs,
        providers,
    }
}

/// Proxy in front of `target` with a decisions endpoint, logging into
/// `logging_dir` when one is given. Returns its port and the logging database
/// path. `target_api_key` becomes `target.apiKey`.
pub async fn spawn_proxy_with_logging(
    target: String,
    target_api_key: Option<&str>,
    decisions: Decisions,
    logging_dir: Option<PathBuf>,
) -> (u16, PathBuf) {
    let db_path = logging_dir.clone().unwrap_or_default().join(DB_FILE_NAME);
    let config = ProxyConfig {
        port: 0,
        target: Target {
            path: target,
            api_key: target_api_key.map(|key| ApiKey::Literal(key.to_string())),
        },
        models: HashMap::new(),
        retry: None,
        logging: logging_dir.map(|path| Logging { path }),
        max_concurrent_requests: None,
        rate_limit: None,
        decisions: Some(decisions),
    };
    let state = Arc::new(ProxyState::new(&config).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    (port, db_path)
}

/// Proxy in front of `target` with a decisions endpoint, without logging.
/// `target_api_key` becomes `target.apiKey`.
pub async fn spawn_proxy(
    target: String,
    target_api_key: Option<&str>,
    decisions: Decisions,
) -> u16 {
    spawn_proxy_with_logging(target, target_api_key, decisions, None)
        .await
        .0
}

pub fn url(port: u16, path: &str) -> String {
    format!("http://127.0.0.1:{port}{path}")
}

/// `POST`s `body` as JSON to the proxy's `/decisions` route.
pub async fn post_decisions(port: u16, body: &Value) -> reqwest::Response {
    post_decisions_with(port, body, &[]).await
}

/// `POST`s `body` as JSON with extra request headers.
pub async fn post_decisions_with(
    port: u16,
    body: &Value,
    headers: &[(&str, &str)],
) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(url(port, "/decisions"))
        .json(body);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.send().await.unwrap()
}

/// `POST`s `body` verbatim, without a content type.
pub async fn post_raw(port: u16, body: &str) -> reqwest::Response {
    reqwest::Client::new()
        .post(url(port, "/decisions"))
        .body(body.to_string())
        .send()
        .await
        .unwrap()
}

fn header(response: &reqwest::Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

pub fn assert_provider(response: &reqwest::Response, expected: &str) {
    assert_eq!(header(response, PROVIDER_HEADER).as_deref(), Some(expected));
}

pub fn assert_no_provider(response: &reqwest::Response) {
    assert_eq!(header(response, PROVIDER_HEADER), None);
}

pub fn assert_attempts(response: &reqwest::Response, expected: u32) {
    assert_eq!(
        header(response, ATTEMPTS_HEADER).as_deref(),
        Some(expected.to_string().as_str())
    );
}
