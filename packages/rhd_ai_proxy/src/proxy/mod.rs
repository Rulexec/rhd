//! HTTP forwarding: URL building, header filtering, the request handler, and
//! streaming pass-through. Forwarding comes with optional upstream timeout +
//! transparent retry, admission control (concurrency cap, rate limit) and a
//! reactive `429` backoff; the upstream send loop itself lives in [`upstream`].
//! The optional Decisions endpoint lives in [`decisions`].

mod decisions;
mod decisions_response;
mod upstream;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use reqwest::Url;
use tokio::sync::Semaphore;

use crate::config::{ConfigError, ModelConfig, Proxy as ProxyConfig};
use crate::logging::{capture_body, fail_logging, start_logging, LoggingContext, LoggingDb};
use crate::rate_limit::RateLimiter;
use crate::timing::ExchangeTimings;
use crate::transform::{inject_extra_body, is_completions_path, normalize_path};

use decisions::DecisionsState;
use upstream::{send_upstream, UpstreamResponse};

const MAX_REQUEST_BODY_BYTES: usize = 50 * 1024 * 1024;

/// Shared state for the proxy handler.
pub struct ProxyState {
    client: reqwest::Client,
    target_base: Url,
    models: HashMap<String, ModelConfig>,
    /// Resolved API key token, if configured. Sent as `Authorization: Bearer <token>`
    /// on every forwarded request, overriding any client-supplied `Authorization` header.
    api_key: Option<String>,
    /// Resolved `proxy.retry` policy, if configured.
    retry: Option<RetryPolicy>,
    /// Chat logging database, when `proxy.logging` is configured.
    logging: Option<Arc<LoggingDb>>,
    /// Sliding-window rate limiter, when `proxy.rateLimit` is configured.
    rate_limit: Option<RateLimiter>,
    /// In-flight cap, when `proxy.maxConcurrentRequests` is configured. A permit
    /// is held from an upstream send until its response stream ends.
    concurrency: Option<Arc<Semaphore>>,
    /// Resolved `proxy.decisions` endpoint, when configured.
    decisions: Option<DecisionsState>,
}

/// Resolved `proxy.retry` configuration in runtime form.
#[derive(Debug, Clone)]
struct RetryPolicy {
    response_timeout: Duration,
    max_attempts: u32,
    /// Append a "Continue" user message to timeout-retry bodies (see
    /// [`crate::transform::append_continue_message`]).
    continue_on_retry: bool,
}

impl ProxyState {
    pub fn new(config: &ProxyConfig) -> Result<Self, ConfigError> {
        let logging = match &config.logging {
            Some(logging) => Some(Arc::new(LoggingDb::open(&logging.path)?)),
            None => None,
        };
        let retry = config.retry.as_ref().map(|retry| RetryPolicy {
            response_timeout: Duration::from_secs(retry.response_timeout_secs),
            max_attempts: retry.max_attempts,
            continue_on_retry: retry.continue_on_retry,
        });
        let rate_limit = config.rate_limit.as_ref().map(|limit| {
            RateLimiter::new(
                limit.requests as usize,
                Duration::from_secs(limit.per_seconds),
            )
        });
        let concurrency = config
            .max_concurrent_requests
            .map(|max| Arc::new(Semaphore::new(max as usize)));
        let target_base = config.target_url()?;
        let api_key = config.api_key()?;
        let decisions = match &config.decisions {
            Some(decisions) => Some(DecisionsState::new(
                decisions,
                &target_base,
                api_key.clone(),
            )?),
            None => None,
        };
        Ok(Self {
            client: reqwest::Client::new(),
            target_base,
            models: config.models.clone(),
            api_key,
            retry,
            logging,
            rate_limit,
            concurrency,
            decisions,
        })
    }

    /// Returns a shared handle to the logging database, when logging is enabled.
    pub fn logging_db(&self) -> Option<Arc<LoggingDb>> {
        self.logging.as_ref().map(Arc::clone)
    }
}

/// Router that forwards every method on every path through the proxy, plus a
/// `POST` route on each `decisions.paths` entry when that endpoint is
/// configured (other methods there get axum's `405`).
pub fn build_router(state: Arc<ProxyState>) -> Router {
    let mut router = Router::new();
    if let Some(decisions) = &state.decisions {
        for path in &decisions.paths {
            router = router.route(path, axum::routing::post(decisions::handle_decisions));
        }
    }
    router.fallback(handle_proxy).with_state(state)
}

async fn handle_proxy(State(state): State<Arc<ProxyState>>, request: Request) -> Response {
    let timings = ExchangeTimings::start();
    let (parts, body) = request.into_parts();
    tracing::info!(method = %parts.method, path = %parts.uri.path(), "incoming request");
    let normalized_path = normalize_path(parts.uri.path());
    let target_url =
        match build_target_url(&state.target_base, &normalized_path, parts.uri.query()) {
            Ok(url) => url,
            Err(err) => {
                timings.emit_summary();
                return (StatusCode::BAD_GATEWAY, err).into_response();
            }
        };

    let raw_body = match axum::body::to_bytes(body, MAX_REQUEST_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(err) => {
            timings.emit_summary();
            return (
                StatusCode::BAD_REQUEST,
                format!("failed to read request body: {err}"),
            )
                .into_response();
        }
    };
    timings.mark_body_read();
    // Start chat logging (completions paths only) before forwarding, so the harness's
    // original request is recorded even when the upstream exchange never completes.
    let logging = match &state.logging {
        Some(db) if is_completions_path(&normalized_path) => {
            start_logging(
                Arc::clone(db),
                parts.method.as_str(),
                parts.uri.path(),
                &raw_body,
                Arc::clone(&timings),
            )
            .await
        }
        _ => None,
    };
    timings.mark_db_record();
    let outcome = inject_extra_body(&normalized_path, &raw_body, &state.models);
    timings.mark_transform();
    match &outcome.injected_model {
        Some(model) => tracing::info!(%model, %target_url, "applied model extraBody override"),
        None => tracing::debug!(path = %normalized_path, "no extraBody override applied"),
    }

    // Pre-collect forwardable headers once; the retry loop rebuilds a fresh
    // upstream request from them on every attempt (HeaderName/HeaderValue
    // clones are cheap).
    let forward_headers = forwardable_headers(&parts.headers, state.api_key.is_some());

    // Retry (timeout + attempts) applies to completions paths only; everything
    // else forwards exactly as before: one attempt, no timeout. Admission
    // control (concurrency cap, rate limit) and the 429 backoff apply to every
    // upstream send.
    let policy = state
        .retry
        .as_ref()
        .filter(|_| is_completions_path(&normalized_path));

    match send_upstream(
        &state,
        state.api_key.as_deref(),
        parts.method,
        target_url.clone(),
        &forward_headers,
        &outcome.body,
        policy,
        &timings,
    )
    .await
    {
        Ok(upstream) => {
            timings.mark_response_headers();
            tracing::info!(
                status = %upstream.status(),
                ttfb_ms = timings.ttfb_elapsed(),
                attempts = timings.attempts(),
                "upstream responded"
            );
            pipe_upstream_response(upstream, logging, timings).await
        }
        Err(failure) => {
            let (status, message) = match &failure {
                UpstreamFailure::Timeout { attempts, timeout } => (
                    StatusCode::GATEWAY_TIMEOUT,
                    format!(
                        "upstream response timeout after {attempts} attempts ({}s each)",
                        timeout.as_secs()
                    ),
                ),
                UpstreamFailure::Transport { err, attempts } => (
                    StatusCode::BAD_GATEWAY,
                    format!("upstream request failed after {attempts} attempts: {err}"),
                ),
            };
            tracing::error!(%target_url, %message, "upstream exchange failed");
            if let Some(ctx) = logging {
                fail_logging(ctx, message.clone()).await;
            } else {
                timings.emit_summary();
            }
            (status, message).into_response()
        }
    }
}

/// How the upstream send ultimately failed after all attempts.
enum UpstreamFailure {
    /// Every attempt timed out waiting for response headers.
    Timeout { attempts: u32, timeout: Duration },
    /// Every attempt failed with a transport error; carries the last one.
    Transport { err: reqwest::Error, attempts: u32 },
}

/// Appends the normalized path (and query) to the target base path.
fn build_target_url(
    base: &Url,
    normalized_path: &str,
    query: Option<&str>,
) -> Result<Url, String> {
    let mut url = base.clone();
    let base_path = base.path().trim_end_matches('/');
    let suffix = normalized_path.trim_start_matches('/');
    let joined = if suffix.is_empty() {
        if base_path.is_empty() {
            "/".to_string()
        } else {
            base_path.to_string()
        }
    } else {
        format!("{}/{}", base_path, suffix)
    };
    url.set_path(&joined);
    let _ = url.set_query(query);
    Ok(url)
}

/// Pipes the upstream response (status, headers, raw byte stream) back to the client.
///
/// The byte stream always relays through the capture task: with logging active the
/// chunks are additionally accumulated and the exchange persisted once the stream
/// ends; without logging the task only records stream-boundary timings and emits the
/// exchange summary.
async fn pipe_upstream_response(
    upstream: UpstreamResponse,
    logging: Option<LoggingContext>,
    timings: Arc<ExchangeTimings>,
) -> Response {
    let status = upstream.status();
    let headers = upstream.headers().clone();
    let mut builder = Response::builder().status(status);
    if let Some(response_headers) = builder.headers_mut() {
        for (name, value) in &headers {
            if is_forwardable_response_header(name) {
                response_headers.insert(name.clone(), value.clone());
            }
        }
    }
    let stream = upstream.into_body_stream();
    // JSON responses (non-streaming) get `choices[0].message` extracted as the
    // assembled message; anything else is treated as a streaming SSE body.
    let response_is_json = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_ascii_lowercase().contains("application/json"))
        .unwrap_or(false);
    let body = capture_body(stream, logging, status.as_u16(), response_is_json, timings);
    builder.body(body).unwrap_or_else(|err| {
        (
            StatusCode::BAD_GATEWAY,
            format!("invalid upstream response: {err}"),
        )
            .into_response()
    })
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    const HOP_BY_HOP: [&str; 7] = [
        "connection",
        "keep-alive",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ];
    HOP_BY_HOP
        .iter()
        .any(|header| name.as_str().eq_ignore_ascii_case(header))
}

fn is_forwardable_request_header(name: &HeaderName) -> bool {
    // `Host` is derived from the target URL by reqwest; `content-length` is recomputed
    // from the (possibly rewritten) body.
    if name.as_str() == "host" || name.as_str() == "content-length" {
        return false;
    }
    !is_hop_by_hop(name)
}

/// Client headers to forward upstream. When an API key is configured it is
/// injected as `Authorization: Bearer <token>` per attempt, so a client-supplied
/// `authorization` header is dropped to avoid sending both.
pub(super) fn forwardable_headers(
    headers: &HeaderMap,
    has_api_key: bool,
) -> Vec<(HeaderName, HeaderValue)> {
    let mut forwardable = Vec::new();
    for (name, value) in headers {
        if has_api_key && name.as_str() == "authorization" {
            continue;
        }
        if is_forwardable_request_header(name) {
            forwardable.push((name.clone(), value.clone()));
        }
    }
    forwardable
}

fn is_forwardable_response_header(name: &HeaderName) -> bool {
    !is_hop_by_hop(name)
}
