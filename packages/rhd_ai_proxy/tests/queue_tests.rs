//! End-to-end tests for the proxy's admission queues: the sliding-window rate
//! limit (`proxy.rateLimit`) and the in-flight cap (`proxy.maxConcurrentRequests`).
//! The reactive 429 backoff lives in `backoff_tests.rs`.
//!
//! These tests run real timers over loopback TCP with a 1 s window, so every
//! bound carries a wide tolerance.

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
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Notify};

use rhd_ai_proxy::config::{Proxy as ProxyConfig, RateLimit, Target};
use rhd_ai_proxy::proxy::{build_router, ProxyState};

/// Lower bound for "waited one window" (the window is always 1 s here). Timers
/// never fire early, so a real wait is always ≥ 1 s; the margin only absorbs
/// clock measurement skew.
const MIN_WINDOW_WAIT: Duration = Duration::from_millis(950);
/// Upper bound for "went out at once" on loopback.
const MAX_BURST: Duration = Duration::from_millis(500);
/// How long a request that must stay queued gets to (wrongly) reach the upstream.
const SETTLE: Duration = Duration::from_millis(150);

// ─── Upstreams ───

/// Reads the body and returns the request's 1-based arrival number.
async fn record_arrival(arrivals: &Mutex<Vec<Instant>>, request: Request) -> usize {
    axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .unwrap();
    let mut arrivals = arrivals.lock().await;
    arrivals.push(Instant::now());
    arrivals.len()
}

/// Records every arrival time and answers `200` at once.
#[derive(Clone, Default)]
struct RecordingUpstream {
    arrivals: Arc<Mutex<Vec<Instant>>>,
}

async fn recording_handler(
    State(upstream): State<RecordingUpstream>,
    request: Request,
) -> Response {
    record_arrival(&upstream.arrivals, request).await;
    Json(json!({"echo": "ok"})).into_response()
}

/// Holds the first `gate_count` arrivals open until released, so their requests
/// stay in flight at the proxy. With `sse`, a held request streams a first
/// chunk before it blocks: headers and a partial body reach the client while
/// the upstream response is still open.
#[derive(Clone)]
struct GatedUpstream {
    arrivals: Arc<Mutex<Vec<Instant>>>,
    gate_count: usize,
    sse: bool,
    release: Arc<Notify>,
}

impl GatedUpstream {
    fn new(gate_count: usize, sse: bool) -> Self {
        Self {
            arrivals: Arc::new(Mutex::new(Vec::new())),
            gate_count,
            sse,
            release: Arc::new(Notify::new()),
        }
    }

    async fn arrival_count(&self) -> usize {
        self.arrivals.lock().await.len()
    }

    /// Releases every held request. One notification per held request, so it
    /// works whether a handler is already parked or parks a moment later.
    fn release_all(&self) {
        for _ in 0..self.gate_count {
            self.release.notify_one();
        }
    }
}

async fn gated_handler(State(upstream): State<GatedUpstream>, request: Request) -> Response {
    let held = record_arrival(&upstream.arrivals, request).await <= upstream.gate_count;
    let release = Arc::clone(&upstream.release);
    if upstream.sse {
        let stream = async_stream::stream! {
            yield Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"data: MARK_ONE\n\n"));
            if held {
                release.notified().await;
            }
            yield Ok(axum::body::Bytes::from_static(b"data: MARK_TWO\n\ndata: [DONE]\n\n"));
        };
        return Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap();
    }
    if held {
        release.notified().await;
    }
    Json(json!({"echo": "ok"})).into_response()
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

/// Proxy in front of `target_path` with the given limits (either may be absent).
async fn spawn_proxy(
    target_path: String,
    rate_limit: Option<(u32, u64)>,
    max_concurrent_requests: Option<u32>,
) -> u16 {
    let config = ProxyConfig {
        port: 0,
        target: Target {
            path: target_path,
            api_key: None,
        },
        models: HashMap::new(),
        retry: None,
        logging: None,
        max_concurrent_requests,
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

fn chat_url(proxy_port: u16) -> String {
    format!("http://127.0.0.1:{proxy_port}/v1/chat/completions")
}

fn chat_body() -> Value {
    json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "Hello"}]})
}

async fn send_chat(client: reqwest::Client, proxy_port: u16) -> reqwest::Response {
    client
        .post(chat_url(proxy_port))
        .json(&chat_body())
        .send()
        .await
        .unwrap()
}

/// Sends `count` chat requests concurrently, one task each (own client, so
/// nothing is multiplexed or pooled between them).
fn fire_chat(proxy_port: u16, count: usize) -> Vec<tokio::task::JoinHandle<reqwest::Response>> {
    (0..count)
        .map(|_| {
            let client = reqwest::Client::new();
            tokio::spawn(async move { send_chat(client, proxy_port).await })
        })
        .collect()
}

async fn wait_for_arrivals(upstream: &GatedUpstream, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while upstream.arrival_count().await < count {
        assert!(
            Instant::now() < deadline,
            "upstream never received {count} requests"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn since(first: Instant, at: Instant) -> Duration {
    at - first
}

// ─── Rate limit ───

#[tokio::test]
async fn queues_requests_beyond_the_rate_limit() {
    // 5 per second: the first five go out at once, the rest wait until the
    // oldest send leaves the 1 s window — and then all go out.
    let upstream = RecordingUpstream::default();
    let addr = spawn_upstream(
        Router::new()
            .fallback(recording_handler)
            .with_state(upstream.clone()),
    )
    .await;
    let proxy_port = spawn_proxy(target_base(addr), Some((5, 1)), None).await;

    for handle in fire_chat(proxy_port, 8) {
        assert_eq!(handle.await.unwrap().status(), StatusCode::OK);
    }

    let arrivals = upstream.arrivals.lock().await.clone();
    let first = arrivals[0];
    assert_eq!(arrivals.len(), 8);
    for arrival in &arrivals[..5] {
        assert!(
            since(first, *arrival) < MAX_BURST,
            "the first five requests share the window budget and go out at once"
        );
    }
    for arrival in &arrivals[5..] {
        assert!(
            since(first, *arrival) >= MIN_WINDOW_WAIT,
            "the sixth request onwards must wait for the window to slide"
        );
    }
}

#[tokio::test]
async fn rate_limit_covers_non_completions_paths_too() {
    // The limit guards every upstream send, `GET /v1/models` included.
    let upstream = RecordingUpstream::default();
    let addr = spawn_upstream(
        Router::new()
            .fallback(recording_handler)
            .with_state(upstream.clone()),
    )
    .await;
    let proxy_port = spawn_proxy(target_base(addr), Some((2, 1)), None).await;

    let mut handles = fire_chat(proxy_port, 2);
    handles.push(tokio::spawn(async move {
        reqwest::Client::new()
            .get(format!("http://127.0.0.1:{proxy_port}/v1/models"))
            .send()
            .await
            .unwrap()
    }));
    for handle in handles {
        assert_eq!(handle.await.unwrap().status(), StatusCode::OK);
    }

    let arrivals = upstream.arrivals.lock().await.clone();
    assert_eq!(arrivals.len(), 3);
    assert!(
        since(arrivals[0], arrivals[2]) >= MIN_WINDOW_WAIT,
        "the third of three concurrent requests is held for one window"
    );
}

// ─── Concurrency cap ───

#[tokio::test]
async fn queues_requests_beyond_the_concurrency_cap() {
    // Cap 5 against an upstream that holds its responses: exactly five requests
    // are in flight, the rest wait; all go out as slots free up.
    let upstream = GatedUpstream::new(5, false);
    let addr = spawn_upstream(
        Router::new()
            .fallback(gated_handler)
            .with_state(upstream.clone()),
    )
    .await;
    let proxy_port = spawn_proxy(target_base(addr), None, Some(5)).await;

    let handles = fire_chat(proxy_port, 8);
    wait_for_arrivals(&upstream, 5).await;
    tokio::time::sleep(SETTLE).await;
    assert_eq!(
        upstream.arrival_count().await,
        5,
        "the cap holds while five requests are in flight"
    );

    upstream.release_all();
    for handle in handles {
        assert_eq!(handle.await.unwrap().status(), StatusCode::OK);
    }
    assert_eq!(
        upstream.arrival_count().await,
        8,
        "the queued requests go out as slots free up"
    );
}

#[tokio::test]
async fn concurrency_slot_is_held_until_the_response_stream_ends() {
    // Cap 1: the first response already delivered its headers and a first
    // chunk, but its upstream stream is still open — the second request must
    // stay queued until that stream ends.
    let upstream = GatedUpstream::new(1, true);
    let addr = spawn_upstream(
        Router::new()
            .fallback(gated_handler)
            .with_state(upstream.clone()),
    )
    .await;
    let proxy_port = spawn_proxy(target_base(addr), None, Some(1)).await;

    let client = reqwest::Client::new();
    let first = client
        .post(chat_url(proxy_port))
        .json(&chat_body())
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let mut stream = first.bytes_stream();
    let chunk = stream.next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&chunk).contains("MARK_ONE"));

    let second = tokio::spawn(async move { send_chat(client, proxy_port).await.status() });
    tokio::time::sleep(SETTLE).await;
    assert_eq!(
        upstream.arrival_count().await,
        1,
        "the second request stays queued while the first response streams"
    );

    upstream.release_all();
    assert_eq!(second.await.unwrap(), StatusCode::OK);
    let mut rest = Vec::new();
    while let Some(chunk) = stream.next().await {
        rest.extend(chunk.unwrap().to_vec());
    }
    assert!(String::from_utf8_lossy(&rest).contains("MARK_TWO"));
    assert_eq!(upstream.arrival_count().await, 2);
}

#[tokio::test]
async fn without_limits_everything_goes_out_at_once() {
    // Neither section configured: the pre-existing behavior, no queueing.
    let upstream = GatedUpstream::new(8, false);
    let addr = spawn_upstream(
        Router::new()
            .fallback(gated_handler)
            .with_state(upstream.clone()),
    )
    .await;
    let proxy_port = spawn_proxy(target_base(addr), None, None).await;

    let handles = fire_chat(proxy_port, 8);
    wait_for_arrivals(&upstream, 8).await;
    upstream.release_all();
    for handle in handles {
        assert_eq!(handle.await.unwrap().status(), StatusCode::OK);
    }
}
