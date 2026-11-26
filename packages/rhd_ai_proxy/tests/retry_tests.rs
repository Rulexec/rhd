//! End-to-end tests for `proxy.retry`: upstream timeout with transparent
//! retry on completions paths (see plans/proxy-timeout-retry.md).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use rhd_ai_proxy::config::{ModelConfig, Proxy as ProxyConfig, Retry, Target};
use rhd_ai_proxy::proxy::{build_router, ProxyState};

// ─── Hanging upstream ───

#[derive(Clone)]
struct ReceivedRequest {
    host: String,
    path: String,
    query: Option<String>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl ReceivedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Upstream that never responds to the first `hang_count` requests, then
/// answers normally. Used to exercise the proxy's timeout + retry: the proxy
/// aborting a hung attempt drops the connection, and with it the handler task.
#[derive(Clone)]
struct HangingUpstream {
    /// Requests seen so far, incremented on arrival.
    seen: Arc<AtomicU32>,
    /// The first N requests (by arrival order) never receive a response.
    hang_count: u32,
    /// Captured requests, in arrival order.
    received: Arc<Mutex<Vec<ReceivedRequest>>>,
    /// Answer non-hung requests with an SSE stream instead of echo JSON.
    sse: bool,
}

impl HangingUpstream {
    fn new(hang_count: u32, sse: bool) -> Self {
        Self {
            seen: Arc::new(AtomicU32::new(0)),
            hang_count,
            received: Arc::new(Mutex::new(Vec::new())),
            sse,
        }
    }

    async fn received_requests(&self) -> Vec<ReceivedRequest> {
        self.received.lock().await.clone()
    }
}

async fn hanging_handler(State(upstream): State<HangingUpstream>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let raw = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let seen = upstream.seen.fetch_add(1, Ordering::SeqCst) + 1;
    let received = ReceivedRequest {
        host: parts
            .headers
            .get("host")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string(),
        path: parts.uri.path().to_string(),
        query: parts.uri.query().map(str::to_string),
        headers: parts
            .headers
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    value.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect(),
        body: raw.to_vec(),
    };
    upstream.received.lock().await.push(received);
    if seen <= upstream.hang_count {
        // Never respond; the proxy's abort drops this task via the connection.
        std::future::pending::<()>().await;
        unreachable!("hanging upstream request never responds");
    }
    if upstream.sse {
        let stream = async_stream::stream! {
            yield Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"data: MARK_ONE\n\n"));
            tokio::time::sleep(Duration::from_millis(50)).await;
            yield Ok(axum::body::Bytes::from_static(b"data: MARK_TWO\n\ndata: [DONE]\n\n"));
        };
        Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap()
    } else {
        Json(json!({"echo": "ok"})).into_response()
    }
}

// ─── Helpers ───

async fn spawn_upstream(router: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    addr
}

fn target_base(addr: SocketAddr) -> String {
    format!("http://{addr}/raw/openrouter/v1")
}

async fn spawn_proxy_with_retry(
    target_path: String,
    models: HashMap<String, ModelConfig>,
    retry: Option<Retry>,
) -> u16 {
    let config = ProxyConfig {
        port: 0,
        target: Target {
            path: target_path,
            api_key: None,
        },
        models,
        retry,
        logging: None,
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
    port
}

fn retry_config(response_timeout_secs: u64, max_attempts: u32) -> Option<Retry> {
    retry_config_with(response_timeout_secs, max_attempts, true)
}

fn retry_config_with(
    response_timeout_secs: u64,
    max_attempts: u32,
    continue_on_retry: bool,
) -> Option<Retry> {
    Some(Retry {
        response_timeout_secs,
        max_attempts,
        continue_on_retry,
    })
}

// ─── Tests ───

#[tokio::test]
async fn retries_on_timeout_and_succeeds_transparently() {
    // First upstream request hangs, second succeeds: the client must get one
    // clean response and never observe the aborted attempt. With the default
    // continueOnRetry, the retry body carries a trailing "Continue" nudge.
    let upstream = HangingUpstream::new(1, false);
    let addr =
        spawn_upstream(Router::new().fallback(hanging_handler).with_state(upstream.clone())).await;
    let proxy_port =
        spawn_proxy_with_retry(target_base(addr), HashMap::new(), retry_config(1, 3)).await;

    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{proxy_port}/v1/chat/completions"
        ))
        .json(&json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "Hello"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap(), json!({"echo": "ok"}));

    let requests = upstream.received_requests().await;
    assert_eq!(requests.len(), 2, "attempt 1 hung, attempt 2 should succeed");
    let first: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let first_messages = first["messages"].as_array().unwrap();
    let second_messages = second["messages"].as_array().unwrap();
    assert_eq!(second_messages.len(), first_messages.len() + 1);
    assert_eq!(
        second_messages.last().unwrap(),
        &json!({"role": "user", "content": "Continue"}),
        "retry must carry exactly one Continue nudge"
    );
    assert_eq!(&second_messages[..first_messages.len()], first_messages);
    // Everything outside `messages` is untouched.
    let mut first_rest = first.as_object().unwrap().clone();
    let mut second_rest = second.as_object().unwrap().clone();
    first_rest.remove("messages");
    second_rest.remove("messages");
    assert_eq!(first_rest, second_rest);
    assert_eq!(requests[0].path, "/raw/openrouter/v1/chat/completions");
    assert_eq!(requests[0].header("content-type"), Some("application/json"));
}

#[tokio::test]
async fn continue_on_retry_false_resends_byte_identical() {
    // Opt-out restores the pre-nudge behavior: byte-identical resends.
    let upstream = HangingUpstream::new(1, false);
    let addr =
        spawn_upstream(Router::new().fallback(hanging_handler).with_state(upstream.clone())).await;
    let proxy_port = spawn_proxy_with_retry(
        target_base(addr),
        HashMap::new(),
        retry_config_with(1, 3, false),
    )
    .await;

    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{proxy_port}/v1/chat/completions"
        ))
        .json(&json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "Hello"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let requests = upstream.received_requests().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].body, requests[1].body,
        "continueOnRetry: false must resend a byte-identical body"
    );
}

#[tokio::test]
async fn retry_attempts_get_distinct_continue_suffixes() {
    // Two hung attempts: retry 2 nudges with "Continue", retry 3 with
    // "Continue " (one trailing space) — each attempt byte-distinct, never
    // stacked (always derived from the original body).
    let upstream = HangingUpstream::new(2, false);
    let addr =
        spawn_upstream(Router::new().fallback(hanging_handler).with_state(upstream.clone())).await;
    let proxy_port =
        spawn_proxy_with_retry(target_base(addr), HashMap::new(), retry_config(1, 3)).await;

    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{proxy_port}/v1/chat/completions"
        ))
        .json(&json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "Hello"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let requests = upstream.received_requests().await;
    assert_eq!(requests.len(), 3, "attempts 1-2 hung, attempt 3 succeeds");
    let original: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let original_messages = original["messages"].as_array().unwrap();
    for (index, expected_content) in [(1usize, "Continue"), (2, "Continue ")] {
        let attempt: Value = serde_json::from_slice(&requests[index].body).unwrap();
        let messages = attempt["messages"].as_array().unwrap();
        assert_eq!(messages.len(), original_messages.len() + 1,
            "attempt {} must carry exactly one nudge, not stacked", index + 1);
        assert_eq!(messages.last().unwrap()["content"], expected_content);
        assert_eq!(&messages[..original_messages.len()], original_messages);
    }
}

#[tokio::test]
async fn continue_nudge_skipped_for_tool_calls_tail() {
    // A user message after unanswered tool_calls is rejected by strict
    // providers: the nudge must be skipped and the body resent verbatim.
    let upstream = HangingUpstream::new(1, false);
    let addr =
        spawn_upstream(Router::new().fallback(hanging_handler).with_state(upstream.clone())).await;
    let proxy_port =
        spawn_proxy_with_retry(target_base(addr), HashMap::new(), retry_config(1, 3)).await;

    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{proxy_port}/v1/chat/completions"
        ))
        .json(&json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "call_1", "type": "function",
                     "function": {"name": "f", "arguments": "{}"}}
                ]}
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let requests = upstream.received_requests().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].body, requests[1].body,
        "tool_calls tail must resend verbatim"
    );
}

#[tokio::test]
async fn continue_nudge_skipped_for_prompt_bodies() {
    // Legacy /completions bodies have no `messages` array: retries stay
    // byte-identical there.
    let upstream = HangingUpstream::new(1, false);
    let addr =
        spawn_upstream(Router::new().fallback(hanging_handler).with_state(upstream.clone())).await;
    let proxy_port =
        spawn_proxy_with_retry(target_base(addr), HashMap::new(), retry_config(1, 3)).await;

    let response = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{proxy_port}/v1/completions"))
        .json(&json!({"model": "gpt-4o", "prompt": "Hello"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let requests = upstream.received_requests().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/raw/openrouter/v1/completions");
    assert_eq!(
        requests[0].body, requests[1].body,
        "prompt-based completions bodies must resend verbatim"
    );
}

#[tokio::test]
async fn returns_504_when_all_attempts_timeout() {
    let upstream = HangingUpstream::new(u32::MAX, false); // always hang
    let addr =
        spawn_upstream(Router::new().fallback(hanging_handler).with_state(upstream.clone())).await;
    let proxy_port =
        spawn_proxy_with_retry(target_base(addr), HashMap::new(), retry_config(1, 2)).await;

    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{proxy_port}/v1/chat/completions"
        ))
        .json(&json!({"model": "gpt-4o", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    let text = response.text().await.unwrap();
    assert!(
        text.contains("2 attempts"),
        "body should mention attempt count: {text}"
    );
    assert_eq!(upstream.received_requests().await.len(), 2);
}

#[tokio::test]
async fn retries_transport_error_then_502() {
    // Connection refused on every attempt: 3 transport-error retries, then 502.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = listener.local_addr().unwrap();
    drop(listener);
    let proxy_port = spawn_proxy_with_retry(
        format!("http://{dead_addr}/v1"),
        HashMap::new(),
        retry_config(1, 3),
    )
    .await;

    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{proxy_port}/v1/chat/completions"
        ))
        .json(&json!({"model": "gpt-4o", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let text = response.text().await.unwrap();
    assert!(
        text.contains("3 attempts"),
        "body should mention attempt count: {text}"
    );
    assert!(
        text.contains("upstream request failed"),
        "body should mention the transport error: {text}"
    );
}

#[tokio::test]
async fn non_completions_paths_do_not_time_out() {
    // Retry is gated to completions paths: GET /v1/models against a hanging
    // upstream must stay pending (no timeout, no retry) exactly as before.
    let upstream = HangingUpstream::new(u32::MAX, false); // always hang
    let addr =
        spawn_upstream(Router::new().fallback(hanging_handler).with_state(upstream.clone())).await;
    let proxy_port =
        spawn_proxy_with_retry(target_base(addr), HashMap::new(), retry_config(1, 2)).await;

    let pending = tokio::time::timeout(
        Duration::from_secs(2),
        reqwest::Client::new()
            .get(format!("http://127.0.0.1:{proxy_port}/v1/models"))
            .send(),
    )
    .await;
    assert!(
        pending.is_err(),
        "non-completions request must not time out (1s timeout configured, waited 2s)"
    );
}

#[tokio::test]
async fn retry_disabled_waits_forever() {
    // No retry section: a hanging completions upstream stays pending — the
    // pre-retry behavior is preserved bit-for-bit.
    let upstream = HangingUpstream::new(u32::MAX, false); // always hang
    let addr =
        spawn_upstream(Router::new().fallback(hanging_handler).with_state(upstream.clone())).await;
    let proxy_port =
        spawn_proxy_with_retry(target_base(addr), HashMap::new(), None).await;

    let pending = tokio::time::timeout(
        Duration::from_secs(2),
        reqwest::Client::new()
            .post(format!(
                "http://127.0.0.1:{proxy_port}/v1/chat/completions"
            ))
            .json(&json!({"model": "gpt-4o", "messages": []}))
            .send(),
    )
    .await;
    assert!(
        pending.is_err(),
        "completions request must stay pending when retry is not configured"
    );
}

#[tokio::test]
async fn sse_streams_normally_after_retry() {
    // First attempt hangs; the successful attempt streams SSE — the retried
    // exchange must still stream incrementally to the client (with the
    // default continueOnRetry nudge on the retried body).
    let upstream = HangingUpstream::new(1, true);
    let addr =
        spawn_upstream(Router::new().fallback(hanging_handler).with_state(upstream.clone())).await;
    let proxy_port =
        spawn_proxy_with_retry(target_base(addr), HashMap::new(), retry_config(1, 3)).await;

    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{proxy_port}/v1/chat/completions"
        ))
        .json(&json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "Hello"}], "stream": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get("content-type").unwrap().to_str().unwrap(),
        "text/event-stream"
    );

    let mut stream = response.bytes_stream();
    let first = stream.next().await.unwrap().unwrap();
    let first_text = String::from_utf8_lossy(&first).to_string();
    assert!(first_text.contains("MARK_ONE"));
    assert!(!first_text.contains("MARK_TWO"));

    let mut rest = Vec::new();
    while let Some(chunk) = stream.next().await {
        rest.extend(chunk.unwrap().to_vec());
    }
    let rest_text = String::from_utf8_lossy(&rest);
    assert!(rest_text.contains("MARK_TWO"));
    assert!(rest_text.contains("[DONE]"));

    let requests = upstream.received_requests().await;
    assert_eq!(requests.len(), 2, "attempt 1 hung, attempt 2 should stream");
    let retried: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(
        retried["messages"].as_array().unwrap().last().unwrap(),
        &json!({"role": "user", "content": "Continue"}),
        "the streamed retry must carry the Continue nudge"
    );
}
