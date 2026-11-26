//! Upstream send loop. Every attempt first passes admission — a concurrency
//! slot (held through the attempt, and through the response stream once one
//! arrives) and a sliding-window rate-limit slot — then rebuilds a fresh
//! upstream request from the pre-collected headers. Response-header timeouts
//! and transport errors are retried per the `proxy.retry` policy; with
//! `proxy.rateLimit` configured, an upstream `429` pauses the limiter for a
//! growing cooldown and is resent after it instead of being piped through.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use bytes::Bytes;
use futures_util::Stream;
use reqwest::Url;
use tokio::sync::OwnedSemaphorePermit;

use crate::rate_limit::{parse_retry_after, MAX_RATE_LIMIT_RETRIES};
use crate::timing::ExchangeTimings;
use crate::transform::append_continue_message;

use super::{ProxyState, RetryPolicy, UpstreamFailure};

/// Waits below this are not queueing at all: an uncontended admission takes
/// microseconds, and timers are rounded up to milliseconds anyway.
const NEGLIGIBLE_WAIT: Duration = Duration::from_millis(1);

/// A wait worth an INFO line of its own. Shorter ones still show up in the
/// exchange timing summary, but a nearly saturated limit would otherwise log
/// one queue line per request.
const REPORTED_WAIT: Duration = Duration::from_millis(50);

/// Records a queue wait for one attempt: in the timing summary from
/// [`NEGLIGIBLE_WAIT`] up, and in an INFO line of its own from
/// [`REPORTED_WAIT`] up.
fn note_queue_wait(
    timings: &ExchangeTimings,
    attempt: u32,
    queued_for: Duration,
    message: &'static str,
    record: fn(&ExchangeTimings, Duration),
) {
    if queued_for < NEGLIGIBLE_WAIT {
        return;
    }
    record(timings, queued_for);
    if queued_for >= REPORTED_WAIT {
        tracing::info!(attempt, queued_ms = millis(queued_for), "{message}");
    }
}

/// A successful upstream send: the response plus the concurrency permit, which
/// must live exactly as long as the response body.
pub(super) struct UpstreamResponse {
    response: reqwest::Response,
    permit: Option<OwnedSemaphorePermit>,
}

impl UpstreamResponse {
    fn new(response: reqwest::Response, permit: Option<OwnedSemaphorePermit>) -> Self {
        Self { response, permit }
    }

    pub(super) fn status(&self) -> StatusCode {
        self.response.status()
    }

    pub(super) fn headers(&self) -> &HeaderMap {
        self.response.headers()
    }

    /// Consumes the response into its body byte stream, handing it the permit.
    pub(super) fn into_body_stream(
        self,
    ) -> PermitStream<impl Stream<Item = Result<Bytes, reqwest::Error>> + Send + 'static> {
        PermitStream {
            _permit: self.permit,
            inner: Box::pin(self.response.bytes_stream()),
        }
    }
}

/// Upstream byte stream owning the concurrency permit. The slot is released
/// when the stream is dropped — after its last chunk, on error, or when an
/// aborted relay drops it — so a response counts as in flight for as long as
/// the provider is still sending it.
pub(super) struct PermitStream<S> {
    _permit: Option<OwnedSemaphorePermit>,
    inner: Pin<Box<S>>,
}

impl<S: Stream> Stream for PermitStream<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<S::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

/// Sends the request upstream, applying admission control and the retry policy.
///
/// `api_key` is sent as `Authorization: Bearer <token>` on every attempt,
/// overriding any `authorization` header in `headers`; the completions path
/// passes the proxy's own key, the decisions path the key of the provider
/// being tried.
///
/// Each attempt takes a concurrency slot and a rate-limit slot, then rebuilds a
/// fresh request from the pre-collected headers and a cloned body slice; a
/// timed-out attempt is aborted by dropping the `send` future (reqwest closes
/// the in-flight connection — mid-response connections never return to the
/// pool). Response-header timeouts and transport errors are retried; any
/// other received HTTP response (including 4xx/5xx) is returned as-is. With
/// `continue_on_retry`, timeout retries append a "Continue" user message to
/// the body (byte-distinct per attempt, never logged); transport retries resend
/// verbatim — the provider never saw the body. `policy = None` performs a
/// single attempt with no timeout — wire behavior identical to the pre-retry
/// proxy.
///
/// The one exception to "returned as-is" is an upstream `429` while
/// `proxy.rateLimit` is configured: it pauses the limiter for a growing
/// cooldown (see [`crate::rate_limit::RateLimiter::penalize`]) and is resent
/// verbatim once that has passed, at most [`MAX_RATE_LIMIT_RETRIES`] times per
/// client request — the next `429` is returned and piped through unchanged.
// The per-provider `api_key` is the eighth parameter, one over clippy's
// limit; grouping them would churn the completions hot path for no gain.
#[allow(clippy::too_many_arguments)]
pub(super) async fn send_upstream(
    state: &ProxyState,
    api_key: Option<&str>,
    method: Method,
    target_url: Url,
    headers: &[(HeaderName, HeaderValue)],
    body: &[u8],
    policy: Option<&RetryPolicy>,
    timings: &Arc<ExchangeTimings>,
) -> Result<UpstreamResponse, UpstreamFailure> {
    let (response_timeout, max_attempts, continue_on_retry) = match policy {
        Some(policy) => (
            Some(policy.response_timeout),
            policy.max_attempts,
            policy.continue_on_retry,
        ),
        None => (None, 1, false),
    };
    let limiter = state.rate_limit.as_ref();
    let mut attempt: u32 = 0;
    // 429s resent so far; they have their own budget and do not count against
    // the timeout/transport retry allowance.
    let mut throttled: u32 = 0;
    // Why the previous attempt was aborted; only timeout retries get the
    // "Continue" nudge (a transport error or a 429 means the provider never
    // processed the body, so there is nothing to cache-bust).
    let mut last_attempt_timed_out = false;
    loop {
        attempt += 1;
        let permit = acquire_concurrency(state, attempt, timings).await;
        if let Some(limiter) = limiter {
            let queued_for = limiter.acquire().await;
            note_queue_wait(
                timings,
                attempt,
                queued_for,
                "rate limit reached, request queued",
                ExchangeTimings::add_rate_limit_wait,
            );
        }
        let mut builder = state.client.request(method.clone(), target_url.clone());
        for (name, value) in headers {
            builder = builder.header(name, value);
        }
        if let Some(token) = api_key {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        let attempt_body = if continue_on_retry && last_attempt_timed_out {
            let nudged = append_continue_message(body, attempt);
            if nudged.as_slice() != body {
                tracing::debug!(attempt, "appended continue nudge to retry attempt");
            }
            nudged
        } else {
            body.to_vec()
        };
        builder = build_timed_forward_body(builder, attempt_body, timings);

        timings.mark_send_started();
        let attempt_started = Instant::now();
        let outcome = match response_timeout {
            Some(timeout) => match tokio::time::timeout(timeout, builder.send()).await {
                Ok(outcome) => outcome,
                Err(_elapsed) => {
                    timings.add_retry_wasted(attempt_started.elapsed());
                    if retry_allowed(attempt, throttled, max_attempts) {
                        tracing::warn!(
                            attempt,
                            max_attempts,
                            "upstream response timeout, retrying"
                        );
                        last_attempt_timed_out = true;
                        continue;
                    }
                    timings.set_attempts(attempt);
                    return Err(UpstreamFailure::Timeout {
                        attempts: attempt,
                        timeout,
                    });
                }
            },
            None => builder.send().await,
        };
        match outcome {
            Ok(response) => {
                // Without rate limiting a 429 keeps the pre-existing behavior:
                // piped through untouched, like every other upstream status.
                let Some(limiter) =
                    limiter.filter(|_| response.status() == StatusCode::TOO_MANY_REQUESTS)
                else {
                    if let Some(limiter) = limiter {
                        limiter.reset();
                    }
                    timings.set_attempts(attempt);
                    return Ok(UpstreamResponse::new(response, permit));
                };
                let retry_after = response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(parse_retry_after);
                // The cooldown applies to every queued request, so it is
                // recorded even once this request's own retry budget is spent.
                let backoff = limiter.penalize(retry_after);
                if throttled >= MAX_RATE_LIMIT_RETRIES {
                    tracing::warn!(
                        attempt,
                        throttled,
                        "upstream rate limited (429), retry budget exhausted; passing the response through"
                    );
                    timings.set_attempts(attempt);
                    return Ok(UpstreamResponse::new(response, permit));
                }
                throttled += 1;
                tracing::warn!(
                    attempt,
                    throttled,
                    max_retries = MAX_RATE_LIMIT_RETRIES,
                    backoff_ms = millis(backoff),
                    retry_after_ms = retry_after.map(millis),
                    "upstream rate limited (429), backing off before retry"
                );
                // Free the in-flight slot for the backoff: the resend re-enters
                // both queues like any other request.
                drop(response);
                drop(permit);
                tokio::time::sleep(backoff).await;
                timings.add_retry_wasted(attempt_started.elapsed());
                last_attempt_timed_out = false;
            }
            Err(err) => {
                timings.add_retry_wasted(attempt_started.elapsed());
                if retry_allowed(attempt, throttled, max_attempts) {
                    tracing::warn!(attempt, max_attempts, %err, "upstream request failed, retrying");
                    last_attempt_timed_out = false;
                    continue;
                }
                timings.set_attempts(attempt);
                return Err(UpstreamFailure::Transport {
                    err,
                    attempts: attempt,
                });
            }
        }
    }
}

/// Whether a timeout/transport failure of `attempt` may be retried. `429` resends
/// have their own budget, so only the other sends count against `max_attempts`.
pub(super) fn retry_allowed(attempt: u32, throttled: u32, max_attempts: u32) -> bool {
    attempt - throttled < max_attempts
}

/// Waits for a free in-flight slot when `proxy.maxConcurrentRequests` is set.
/// The permit is held by the caller through the attempt; on success it travels
/// with the response stream (see [`PermitStream`]).
async fn acquire_concurrency(
    state: &ProxyState,
    attempt: u32,
    timings: &ExchangeTimings,
) -> Option<OwnedSemaphorePermit> {
    let semaphore = Arc::clone(state.concurrency.as_ref()?);
    let queued_at = Instant::now();
    // Fails only on a closed semaphore, which the proxy never does.
    let permit = semaphore
        .acquire_owned()
        .await
        .expect("concurrency semaphore is never closed");
    note_queue_wait(
        timings,
        attempt,
        queued_at.elapsed(),
        "concurrency limit reached, request queued",
        ExchangeTimings::add_concurrency_wait,
    );
    Some(permit)
}

/// Wraps the forward body in a single-chunk stream that records when reqwest
/// hands it to the upstream connection (`upload_done` boundary, ≈ write-to-socket
/// time for the buffered body, including connect/TLS on a pool miss).
///
/// An explicit `content-length` keeps identity framing identical to the previous
/// known-length body — without it an unknown-length stream would switch the
/// request to chunked transfer-encoding. Empty bodies are forwarded as before.
fn build_timed_forward_body(
    builder: reqwest::RequestBuilder,
    body: Vec<u8>,
    timings: &Arc<ExchangeTimings>,
) -> reqwest::RequestBuilder {
    if body.is_empty() {
        return builder.body(Vec::<u8>::new());
    }
    let len = body.len();
    let body_timings = Arc::clone(timings);
    let stream = async_stream::stream! {
        body_timings.mark_upload_done();
        yield Ok::<bytes::Bytes, std::io::Error>(bytes::Bytes::from(body));
    };
    builder
        .header("content-length", len.to_string())
        .body(reqwest::Body::wrap_stream(stream))
}

pub(super) fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}
