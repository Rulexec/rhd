//! HTTP forwarding: URL building, header filtering, request forwarding, streaming pass-through.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::HeaderName;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Router;
use reqwest::Url;

use crate::config::{ConfigError, ModelConfig, Proxy as ProxyConfig};
use crate::logging::{capture_body, fail_logging, start_logging, LoggingContext, LoggingDb};
use crate::timing::ExchangeTimings;
use crate::transform::{inject_extra_body, is_completions_path, normalize_path};

const MAX_REQUEST_BODY_BYTES: usize = 50 * 1024 * 1024;

/// Shared state for the proxy handler.
pub struct ProxyState {
    client: reqwest::Client,
    target_base: Url,
    models: HashMap<String, ModelConfig>,
    /// Resolved API key token, if configured. Sent as `Authorization: Bearer <token>`
    /// on every forwarded request, overriding any client-supplied `Authorization` header.
    api_key: Option<String>,
    /// Chat logging database, when `proxy.logging` is configured.
    logging: Option<Arc<LoggingDb>>,
}

impl ProxyState {
    pub fn new(config: &ProxyConfig) -> Result<Self, ConfigError> {
        let logging = match &config.logging {
            Some(logging) => Some(Arc::new(LoggingDb::open(&logging.path)?)),
            None => None,
        };
        Ok(Self {
            client: reqwest::Client::new(),
            target_base: config.target_url()?,
            models: config.models.clone(),
            api_key: config.api_key()?,
            logging,
        })
    }
}

/// Router that forwards every method on every path through the proxy.
pub fn build_router(state: Arc<ProxyState>) -> Router {
    Router::new().fallback(handle_proxy).with_state(state)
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

    let mut builder = state.client.request(parts.method, target_url.clone());
    let has_api_key = state.api_key.is_some();
    for (name, value) in parts.headers {
        let Some(name) = name else { continue };
        // When an API key is configured it is injected as `Authorization: Bearer <token>`
        // below, so drop any client-supplied `authorization` header to avoid sending both.
        if has_api_key && name.as_str() == "authorization" {
            continue;
        }
        if is_forwardable_request_header(&name) {
            builder = builder.header(name, value);
        }
    }
    if let Some(token) = &state.api_key {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    builder = build_timed_forward_body(builder, outcome.body, &timings);

    timings.mark_send_started();
    match builder.send().await {
        Ok(upstream) => {
            timings.mark_response_headers();
            tracing::info!(
                status = %upstream.status(),
                ttfb_ms = timings.ttfb_elapsed(),
                "upstream responded"
            );
            pipe_upstream_response(upstream, logging, timings).await
        }
        Err(err) => {
            tracing::error!(%err, %target_url, "upstream request failed");
            if let Some(ctx) = logging {
                fail_logging(ctx, format!("upstream request failed: {err}")).await;
            } else {
                timings.emit_summary();
            }
            (
                StatusCode::BAD_GATEWAY,
                format!("upstream request failed: {err}"),
            )
                .into_response()
        }
    }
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
    upstream: reqwest::Response,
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
    let stream = upstream.bytes_stream();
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

fn is_forwardable_response_header(name: &HeaderName) -> bool {
    !is_hop_by_hop(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn builds_target_url_with_v1_normalized() {
        let base = url("https://example.org/raw/openrouter/v1");
        let normalized = normalize_path("/v1/chat/completions");
        let built = build_target_url(&base, &normalized, None).unwrap();
        assert_eq!(
            built.as_str(),
            "https://example.org/raw/openrouter/v1/chat/completions"
        );
    }

    #[test]
    fn builds_target_url_without_v1_prefix() {
        let base = url("https://example.org/raw/openrouter/v1");
        let normalized = normalize_path("/chat/completions");
        let built = build_target_url(&base, &normalized, None).unwrap();
        assert_eq!(
            built.as_str(),
            "https://example.org/raw/openrouter/v1/chat/completions"
        );
    }

    #[test]
    fn builds_target_url_with_query_and_trailing_slash_base() {
        let base = url("http://127.0.0.1:9000/v1/");
        let normalized = normalize_path("/v1/chat/completions");
        let built = build_target_url(&base, &normalized, Some("foo=bar")).unwrap();
        assert_eq!(built.as_str(), "http://127.0.0.1:9000/v1/chat/completions?foo=bar");
    }

    #[test]
    fn builds_target_url_on_host_only_base() {
        let base = url("http://127.0.0.1:9000");
        let normalized = normalize_path("/v1/chat/completions");
        let built = build_target_url(&base, &normalized, None).unwrap();
        assert_eq!(built.as_str(), "http://127.0.0.1:9000/chat/completions");
    }

    #[test]
    fn request_headers_drop_host_content_length_and_hop_by_hop() {
        assert!(!is_forwardable_request_header(&header::HOST));
        assert!(!is_forwardable_request_header(&header::CONTENT_LENGTH));
        assert!(!is_forwardable_request_header(&header::CONNECTION));
        assert!(!is_forwardable_request_header(&header::TRANSFER_ENCODING));
        assert!(is_forwardable_request_header(&header::AUTHORIZATION));
        assert!(is_forwardable_request_header(&header::CONTENT_TYPE));
        assert!(is_forwardable_request_header(&header::ACCEPT));
    }

    #[test]
    fn response_headers_keep_content_type_but_drop_transfer_encoding() {
        assert!(!is_forwardable_response_header(&header::TRANSFER_ENCODING));
        assert!(!is_forwardable_response_header(&header::UPGRADE));
        assert!(is_forwardable_response_header(&header::CONTENT_TYPE));
        assert!(is_forwardable_response_header(&header::CONTENT_LENGTH));
    }
}
