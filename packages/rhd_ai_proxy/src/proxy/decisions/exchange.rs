//! One provider attempt: the request body with the provider's `model`, sent
//! through the shared upstream loop with the provider's key and the decisions
//! timeout; the whole response is then read and classified.

use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, HeaderName, HeaderValue, Method};
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use serde_json::{Map, Value};

use super::super::decisions_response::{classify_upstream, AttemptOutcome};
use super::super::upstream::{send_upstream, UpstreamResponse};
use super::DecisionProviderState;
use crate::proxy::{
    forwardable_headers, is_forwardable_response_header, ProxyState, RetryPolicy, UpstreamFailure,
};
use crate::timing::ExchangeTimings;

/// Cap on one upstream response body; a decisions answer is a few KB.
const MAX_DECISIONS_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// What one provider attempt left behind.
#[derive(Clone)]
pub(super) struct Attempt {
    /// The provider that was tried.
    pub(super) provider: String,
    pub(super) outcome: AttemptOutcome,
    /// Upstream response headers to pass on when this attempt is the final
    /// answer; empty unless a response arrived.
    pub(super) headers: Vec<(HeaderName, HeaderValue)>,
}

impl Attempt {
    /// An attempt that produced no response worth passing headers for.
    pub(super) fn failed(provider: &DecisionProviderState, outcome: AttemptOutcome) -> Self {
        Self {
            provider: provider.name.clone(),
            outcome,
            headers: Vec::new(),
        }
    }
}

/// One provider attempt: send the request with the provider's model and key,
/// read the whole response and classify it.
pub(super) async fn try_provider(
    state: &ProxyState,
    response_timeout: Duration,
    provider: &DecisionProviderState,
    request_headers: &HeaderMap,
    request_body: &Map<String, Value>,
    timings: &Arc<ExchangeTimings>,
) -> Attempt {
    // One attempt, no "Continue" nudge: a decisions body has no messages.
    let policy = RetryPolicy {
        response_timeout,
        max_attempts: 1,
        continue_on_retry: false,
    };
    // Unreachable for a body parsed from JSON; the attempt then fails like any
    // other instead of sending an empty body.
    let body = match upstream_body(request_body, &provider.model) {
        Ok(body) => body,
        Err(err) => {
            let outcome =
                AttemptOutcome::Transport(format!("request body serialization failed: {err}"));
            return Attempt::failed(provider, outcome);
        }
    };
    let headers = upstream_request_headers(request_headers, provider.api_key.is_some());
    let sent = send_upstream(
        state,
        provider.api_key.as_deref(),
        Method::POST,
        provider.url.clone(),
        &headers,
        &body,
        Some(&policy),
        timings,
    )
    .await;
    match sent {
        Ok(upstream) => receive(upstream, provider, response_timeout, timings).await,
        Err(UpstreamFailure::Timeout { .. }) => Attempt::failed(provider, AttemptOutcome::Timeout),
        Err(UpstreamFailure::Transport { err, .. }) => {
            Attempt::failed(provider, AttemptOutcome::Transport(err.to_string()))
        }
    }
}

/// The request body with its top-level `model` replaced by the provider's.
/// Every other field is preserved as sent.
fn upstream_body(
    request_body: &Map<String, Value>,
    model: &str,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut forwarded = request_body.clone();
    forwarded.insert("model".to_string(), Value::String(model.to_string()));
    serde_json::to_vec(&forwarded)
}

/// Reads a received upstream response to the end and classifies it.
async fn receive(
    upstream: UpstreamResponse,
    provider: &DecisionProviderState,
    timeout: Duration,
    timings: &Arc<ExchangeTimings>,
) -> Attempt {
    timings.mark_response_headers();
    let status = upstream.status();
    let headers = pass_on_headers(upstream.headers());
    let raw = read_body(upstream.into_body_stream(), timeout).await;
    timings.mark_stream_done();
    let outcome = match raw {
        Ok(raw) => classify_upstream(status, &raw, provider.unwrap.as_deref()),
        Err(outcome) => return Attempt::failed(provider, outcome),
    };
    Attempt {
        provider: provider.name.clone(),
        outcome,
        headers,
    }
}

/// Reads an upstream body to the end, bounded by the attempt timeout and
/// [`MAX_DECISIONS_RESPONSE_BYTES`]. Response headers are no guarantee that
/// the body follows: a provider that stalls halfway would otherwise hold its
/// concurrency slot for as long as the client waits.
async fn read_body(
    stream: impl Stream<Item = Result<Bytes, reqwest::Error>>,
    timeout: Duration,
) -> Result<Vec<u8>, AttemptOutcome> {
    let read = async {
        let mut stream = std::pin::pin!(stream);
        let mut body = Vec::new();
        while let Some(chunk) = stream.as_mut().next().await {
            let chunk = chunk.map_err(|err| AttemptOutcome::Transport(err.to_string()))?;
            if body.len() + chunk.len() > MAX_DECISIONS_RESPONSE_BYTES {
                return Err(AttemptOutcome::Invalid);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    };
    tokio::time::timeout(timeout, read)
        .await
        .unwrap_or(Err(AttemptOutcome::Timeout))
}

/// Client headers to send upstream: the forwardable ones minus
/// `accept-encoding`. The response is parsed as JSON, so the provider must not
/// compress it; reqwest adds no `accept-encoding` of its own.
fn upstream_request_headers(
    request_headers: &HeaderMap,
    has_api_key: bool,
) -> Vec<(HeaderName, HeaderValue)> {
    forwardable_headers(request_headers, has_api_key)
        .into_iter()
        .filter(|(name, _)| name.as_str() != "accept-encoding")
        .collect()
}

/// Upstream response headers worth passing on with a re-serialized body:
/// everything forwardable except the headers that describe the original bytes.
fn pass_on_headers(headers: &HeaderMap) -> Vec<(HeaderName, HeaderValue)> {
    headers
        .iter()
        .filter(|(name, _)| !describes_original_bytes(name))
        .filter(|(name, _)| is_forwardable_response_header(name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

fn describes_original_bytes(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "content-length" | "content-type" | "content-encoding"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header;

    fn request_body() -> Map<String, Value> {
        serde_json::from_value::<Map<String, Value>>(serde_json::json!({
            "model": "any",
            "state": "charged twice",
            "questions": {"refund": {"type": "noul", "instructions": "money back?"}},
            "session_id": "session-1",
            "user": "user-1"
        }))
        .unwrap()
    }

    #[test]
    fn upstream_body_replaces_only_the_model() {
        let bytes = upstream_body(&request_body(), "model-b").unwrap();
        let forwarded: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            forwarded,
            serde_json::json!({
                "model": "model-b",
                "state": "charged twice",
                "questions": {"refund": {"type": "noul", "instructions": "money back?"}},
                "session_id": "session-1",
                "user": "user-1"
            })
        );
    }

    #[test]
    fn pass_on_headers_drops_every_header_describing_the_original_bytes() {
        let mut headers = HeaderMap::new();
        for name in [
            header::CONTENT_LENGTH,
            header::CONTENT_TYPE,
            header::CONTENT_ENCODING,
            header::CONNECTION,
            header::RETRY_AFTER,
        ] {
            headers.insert(name, HeaderValue::from_static("x"));
        }
        headers.insert("x-request-id", HeaderValue::from_static("req-1"));
        let passed: HeaderMap = pass_on_headers(&headers).into_iter().collect();
        assert_eq!(passed.len(), 2, "{passed:?}");
        assert_eq!(passed[header::RETRY_AFTER], "x");
        assert_eq!(passed["x-request-id"], "req-1");
    }

    #[test]
    fn upstream_request_headers_drop_accept_encoding_and_a_replaced_authorization() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("gzip, br"),
        );
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer sk-client"),
        );
        let forwarded: HeaderMap = upstream_request_headers(&headers, true)
            .into_iter()
            .collect();
        assert_eq!(forwarded.len(), 1, "{forwarded:?}");
        assert_eq!(forwarded[header::CONTENT_TYPE], "application/json");

        // Without any key configured the client's own authorization goes through.
        let forwarded: HeaderMap = upstream_request_headers(&headers, false)
            .into_iter()
            .collect();
        assert_eq!(forwarded.len(), 2, "{forwarded:?}");
        assert_eq!(forwarded[header::AUTHORIZATION], "Bearer sk-client");
    }
}
