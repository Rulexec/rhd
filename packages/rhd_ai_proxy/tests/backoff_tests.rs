//! End-to-end tests for the reactive 429 backoff (`proxy.rateLimit`): an
//! upstream `429` pauses the limiter for a growing cooldown, the request is
//! resent transparently once it has passed, and the last `429` is passed
//! through when the retry budget is spent.
//!
//! These tests run real timers over loopback TCP (a 1 s base cooldown), so
//! every bound carries a wide tolerance.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use axum::Router;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use rhd_ai_proxy::config::{Proxy as ProxyConfig, RateLimit, Target};
use rhd_ai_proxy::proxy::{build_router, ProxyState};

/// Lower bound for a cooldown of `secs` seconds. Timers never fire early, so a
/// real wait always meets it; the margin only absorbs clock measurement skew.
fn at_least(secs: u64) -> Duration {
    Duration::from_secs(secs) - Duration::from_millis(50)
}

/// Upper bound for "went out before the first 429 came back" on loopback.
const MAX_BURST: Duration = Duration::from_millis(500);

// ─── Throttling upstream ───

/// Answers the first `throttle_count` arrivals with `429` (carrying
/// `retry_after` when set), everything after with `200`. Records every arrival
/// time and request body.
#[derive(Clone)]
struct ThrottlingUpstream {
    arrivals: Arc<Mutex<Vec<Instant>>>,
    bodies: Arc<Mutex<Vec<Vec<u8>>>>,
    throttle_count: usize,
    retry_after: Option<&'static str>,
}

impl ThrottlingUpstream {
    fn new(throttle_count: usize, retry_after: Option<&'static str>) -> Self {
        Self {
            arrivals: Arc::new(Mutex::new(Vec::new())),
            bodies: Arc::new(Mutex::new(Vec::new())),
            throttle_count,
            retry_after,
        }
    }

    async fn arrivals(&self) -> Vec<Instant> {
        self.arrivals.lock().await.clone()
    }

    async fn bodies(&self) -> Vec<Vec<u8>> {
        self.bodies.lock().await.clone()
    }
}

async fn throttling_handler(
    State(upstream): State<ThrottlingUpstream>,
    request: Request,
) -> Response {
    let raw = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .unwrap();
    let throttled = {
        let mut arrivals = upstream.arrivals.lock().await;
        arrivals.push(Instant::now());
        arrivals.len() <= upstream.throttle_count
    };
    upstream.bodies.lock().await.push(raw.to_vec());
    if !throttled {
        return Json(json!({"echo": "ok"})).into_response();
    }
    let mut builder = Response::builder()
        .status(StatusCode::TOO_MANY_REQUESTS)
        .header("content-type", "application/json");
    if let Some(retry_after) = upstream.retry_after {
        builder = builder.header("retry-after", retry_after);
    }
    builder
        .body(Body::from(
            r#"{"error": {"message": "rate limited", "type": "rate_limit_error"}}"#,
        ))
        .unwrap()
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

/// Proxy in front of `target_path`; rate limiting is off unless `rate_limit`
/// is given as `(requests, perSeconds)`.
async fn spawn_proxy(target_path: String, rate_limit: Option<(u32, u64)>) -> u16 {
    let config = ProxyConfig {
        port: 0,
        target: Target {
            path: target_path,
            api_key: None,
        },
        models: HashMap::new(),
        retry: None,
        logging: None,
        max_concurrent_requests: None,
        rate_limit: rate_limit.map(|(requests, per_seconds)| RateLimit {
            requests,
            per_seconds,
        }),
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

/// A window the tests never fill, so only the 429 cooldown can delay a send.
const RATE_LIMIT_ONLY: Option<(u32, u64)> = Some((1_000, 1));

fn chat_url(proxy_port: u16) -> String {
    format!("http://127.0.0.1:{proxy_port}/v1/chat/completions")
}

fn chat_body() -> Value {
    json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "Hello"}]})
}

async fn send_chat(proxy_port: u16) -> reqwest::Response {
    reqwest::Client::new()
        .post(chat_url(proxy_port))
        .json(&chat_body())
        .send()
        .await
        .unwrap()
}

fn since(first: Instant, at: Instant) -> Duration {
    at - first
}

// ─── Tests ───

#[tokio::test]
async fn retries_429_after_backoff_and_hides_it_from_the_client() {
    // The first send is throttled with `retry-after: 2`; the resend goes out
    // only after that hint and the client sees one clean exchange.
    let upstream = ThrottlingUpstream::new(1, Some("2"));
    let addr = spawn_upstream(
        Router::new()
            .fallback(throttling_handler)
            .with_state(upstream.clone()),
    )
    .await;
    let proxy_port = spawn_proxy(target_base(addr), RATE_LIMIT_ONLY).await;

    let response = send_chat(proxy_port).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"echo": "ok"})
    );

    let arrivals = upstream.arrivals().await;
    assert_eq!(arrivals.len(), 2, "the throttled send plus its resend");
    assert!(
        since(arrivals[0], arrivals[1]) >= at_least(2),
        "the resend honours the upstream retry-after hint"
    );
    let bodies = upstream.bodies().await;
    assert_eq!(bodies.len(), 2);
    assert_eq!(
        bodies[0], bodies[1],
        "a 429 resend is byte-identical: the provider never processed the body"
    );
}

#[tokio::test]
async fn retries_429_on_non_completions_paths_too() {
    // Backoff guards every upstream send, `GET /v1/models` included; without a
    // retry-after hint the base cooldown of 1 s applies.
    let upstream = ThrottlingUpstream::new(1, None);
    let addr = spawn_upstream(
        Router::new()
            .fallback(throttling_handler)
            .with_state(upstream.clone()),
    )
    .await;
    let proxy_port = spawn_proxy(target_base(addr), RATE_LIMIT_ONLY).await;

    let response = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{proxy_port}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let arrivals = upstream.arrivals().await;
    assert_eq!(arrivals.len(), 2);
    assert!(since(arrivals[0], arrivals[1]) >= at_least(1));
}

#[tokio::test]
async fn passes_429_through_once_the_retry_budget_is_spent() {
    // An upstream that always throttles: the original send, two resends after
    // the growing cooldowns (1 s, then 2 s), then the last 429 reaches the
    // client untouched.
    let upstream = ThrottlingUpstream::new(usize::MAX, None);
    let addr = spawn_upstream(
        Router::new()
            .fallback(throttling_handler)
            .with_state(upstream.clone()),
    )
    .await;
    let proxy_port = spawn_proxy(target_base(addr), RATE_LIMIT_ONLY).await;

    let response = send_chat(proxy_port).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"]["type"],
        "rate_limit_error",
        "the upstream 429 body is passed through unchanged"
    );

    let arrivals = upstream.arrivals().await;
    assert_eq!(arrivals.len(), 3, "the original send plus two resends");
    assert!(since(arrivals[0], arrivals[1]) >= at_least(1));
    assert!(
        since(arrivals[1], arrivals[2]) >= at_least(2),
        "the cooldown doubles on the second consecutive 429"
    );
}

#[tokio::test]
async fn passes_429_through_immediately_without_rate_limit() {
    // No `rateLimit` section: a 429 is piped through at once, like any other
    // upstream status — the pre-existing behavior.
    let upstream = ThrottlingUpstream::new(usize::MAX, None);
    let addr = spawn_upstream(
        Router::new()
            .fallback(throttling_handler)
            .with_state(upstream.clone()),
    )
    .await;
    let proxy_port = spawn_proxy(target_base(addr), None).await;

    let response = send_chat(proxy_port).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(upstream.arrivals().await.len(), 1, "no resend");
}

#[tokio::test]
async fn concurrent_429s_slow_down_every_queued_request() {
    // Two requests are throttled at once. The cooldown is global and grows
    // with every consecutive 429, so neither resend leaves before the longer
    // (second) cooldown has passed — each request is slowed down by the other's
    // 429 too. Both still end in one clean exchange.
    let upstream = ThrottlingUpstream::new(2, None);
    let addr = spawn_upstream(
        Router::new()
            .fallback(throttling_handler)
            .with_state(upstream.clone()),
    )
    .await;
    let proxy_port = spawn_proxy(target_base(addr), RATE_LIMIT_ONLY).await;

    let handles: Vec<_> = (0..2)
        .map(|_| tokio::spawn(async move { send_chat(proxy_port).await.status() }))
        .collect();
    for handle in handles {
        assert_eq!(handle.await.unwrap(), StatusCode::OK);
    }

    let arrivals = upstream.arrivals().await;
    let first = arrivals[0];
    assert_eq!(arrivals.len(), 4, "two throttled sends, two resends");
    assert!(since(first, arrivals[1]) < MAX_BURST);
    assert!(
        since(first, arrivals[2]) >= at_least(2) && since(first, arrivals[3]) >= at_least(2),
        "both resends wait for the cooldown doubled by the second 429"
    );
}
