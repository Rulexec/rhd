//! The client response at the end of a decisions request: the proxy headers,
//! the JSON error shape, and the timing summary that every exit emits.

use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use super::super::decisions_response::{normalized_error, proxy_error, AttemptOutcome};
use super::super::upstream::millis;
use super::exchange::Attempt;
use crate::logging::decisions::{finish_decision_logging, DecisionLog};
use crate::timing::ExchangeTimings;

const PROVIDER_HEADER: &str = "x-ai-proxy-provider";
const ATTEMPTS_HEADER: &str = "x-ai-proxy-attempts";
const NO_ANSWER: &str = "no decisions provider answered";

/// A finished decisions response, before the timing bookkeeping.
pub(super) struct Reply {
    pub(super) status: StatusCode,
    pub(super) body: Value,
    /// Answering provider; set on success only.
    pub(super) provider: Option<String>,
    /// Upstream response headers to pass on.
    pub(super) headers: Vec<(HeaderName, HeaderValue)>,
}

impl Reply {
    /// A response the proxy produces itself: no provider's headers, no
    /// provider header.
    fn own(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            body: proxy_error(status, message),
            provider: None,
            headers: Vec::new(),
        }
    }
}

/// Response for a chain that no provider answered: the last `4xx` when any
/// provider produced one, else the last outcome mapped to a proxy status.
pub(super) fn failure_reply(
    attempt: Option<Attempt>,
    attempts: u32,
    timeout: Duration,
    elapsed: Duration,
) -> Reply {
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let Some(Attempt {
        provider,
        outcome,
        headers,
    }) = attempt
    else {
        return Reply::own(unavailable, NO_ANSWER);
    };
    let gateway = StatusCode::BAD_GATEWAY;
    let (status, reply) = match &outcome {
        AttemptOutcome::Http { status, body } => (
            *status,
            Reply {
                status: *status,
                body: normalized_error(*status, body),
                provider: None,
                headers,
            },
        ),
        AttemptOutcome::Invalid => (
            gateway,
            Reply::own(
                gateway,
                format!("no decisions provider returned a valid answer ({attempts} tried)"),
            ),
        ),
        AttemptOutcome::Timeout => {
            let secs = timeout.as_secs();
            let message =
                format!("no decisions provider answered within {secs}s ({attempts} tried)");
            (
                StatusCode::GATEWAY_TIMEOUT,
                Reply::own(StatusCode::GATEWAY_TIMEOUT, message),
            )
        }
        AttemptOutcome::Transport(reason) => {
            let message = format!(
                "upstream request failed for every decisions provider ({attempts} tried): {reason}"
            );
            (gateway, Reply::own(gateway, message))
        }
        // A success ends the request inside the provider loop.
        AttemptOutcome::Success { .. } => (unavailable, Reply::own(unavailable, NO_ANSWER)),
    };
    tracing::warn!(
        provider = %provider,
        status = status.as_u16(),
        attempts,
        elapsed_ms = millis(elapsed),
        "decisions request failed"
    );
    reply
}

/// `400`/`404`/`500` exit before any provider is tried. `reason` is logged;
/// `message` goes to the client only, since it may echo request content.
pub(super) async fn reject(
    timings: &ExchangeTimings,
    log: Option<DecisionLog>,
    status: StatusCode,
    reason: &'static str,
    message: &str,
) -> Response {
    tracing::warn!(
        status = status.as_u16(),
        reason,
        "decisions request rejected"
    );
    let reply = Reply::own(status, message);
    respond(reply, 0, timings, log).await
}

/// Adds the proxy headers, records the attempt count and emits the timing
/// summary — the single exit of every decisions response. With a `log`, the
/// row is completed with the serialized reply right before that bookkeeping.
pub(super) async fn respond(
    reply: Reply,
    attempts: u32,
    timings: &ExchangeTimings,
    log: Option<DecisionLog>,
) -> Response {
    let (status, body) = match serde_json::to_vec(&reply.body) {
        Ok(body) => (reply.status, body),
        Err(err) => {
            tracing::error!(%err, "failed to serialize the decisions response");
            let status = StatusCode::INTERNAL_SERVER_ERROR;
            let fallback = proxy_error(status, "failed to serialize the decisions response");
            (status, fallback.to_string().into_bytes())
        }
    };
    // The row shows what the client gets, the 500 fallback included.
    finish_decision_logging(log, status.as_u16(), &body, reply.provider.as_deref(), attempts)
        .await;
    timings.overwrite_attempts(attempts);
    timings.emit_summary();
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(ATTEMPTS_HEADER, attempts.to_string());
    if let Some(provider) = &reply.provider {
        builder = builder.header(PROVIDER_HEADER, provider);
    }
    if let Some(headers) = builder.headers_mut() {
        for (name, value) in reply.headers {
            headers.insert(name, value);
        }
    }
    builder.body(Body::from(body)).unwrap_or_else(|err| {
        (
            StatusCode::BAD_GATEWAY,
            format!("invalid upstream response: {err}"),
        )
            .into_response()
    })
}
