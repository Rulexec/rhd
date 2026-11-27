//! Decisions endpoint: a `POST` route on each configured path, served by a
//! prioritized list of providers. The request's `model` selects the chain —
//! the `anyModel` alias tries every provider in list order until one returns a
//! valid answer, a listed model goes to its provider only — and only the
//! top-level `model` is rewritten for the upstream. Every attempt goes through
//! the shared upstream send loop, so it takes the same concurrency and
//! rate-limit slots and the same `429` backoff as a completions send. One
//! attempt is made in [`exchange`]; the client response is assembled in [`reply`].

mod exchange;
mod reply;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use reqwest::Url;
use serde_json::{Map, Value};

use super::decisions_response::{normalized_success, AttemptOutcome};
use super::upstream::millis;
use super::{ProxyState, MAX_REQUEST_BODY_BYTES};
use crate::config::{ConfigError, Decisions};
use crate::logging::decisions::start_decision_logging;
use crate::timing::ExchangeTimings;

use exchange::{try_provider, Attempt};
use reply::{failure_reply, reject, respond, Reply};

/// Process-wide counter that keeps generated ids apart within one nanosecond.
static REQUEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Resolved `proxy.decisions` configuration in runtime form.
pub(super) struct DecisionsState {
    /// Client-facing routes, registered by `build_router`.
    pub(super) paths: Vec<String>,
    any_model: String,
    response_timeout: Duration,
    providers: Vec<DecisionProviderState>,
}

/// One provider with its upstream URL and API key resolved.
struct DecisionProviderState {
    name: String,
    /// Written into the upstream body's top-level `model`.
    model: String,
    url: Url,
    /// The provider's own key, else the inherited `target.apiKey`.
    api_key: Option<String>,
    /// Body key holding the real payload, for providers that wrap it.
    unwrap: Option<String>,
}

impl DecisionsState {
    /// Resolves every provider's URL and key. A provider without its own
    /// `apiKey` inherits `default_api_key` (the resolved `target.apiKey`).
    pub(super) fn new(
        config: &Decisions,
        target: &Url,
        default_api_key: Option<String>,
    ) -> Result<Self, ConfigError> {
        if config.providers.is_empty() {
            return Err(ConfigError::InvalidDecisions {
                detail: "providers must list at least one provider".to_string(),
            });
        }
        let providers = config
            .providers
            .iter()
            .map(|provider| {
                Ok(DecisionProviderState {
                    name: provider.name.clone(),
                    model: provider.model.clone(),
                    url: provider.resolve_url(target)?,
                    api_key: provider
                        .resolve_api_key()?
                        .or_else(|| default_api_key.clone()),
                    unwrap: provider.unwrap.clone(),
                })
            })
            .collect::<Result<Vec<_>, ConfigError>>()?;
        Ok(Self {
            paths: config.paths.clone(),
            any_model: config.any_model.clone(),
            response_timeout: Duration::from_secs(config.response_timeout_secs),
            providers,
        })
    }

    /// The providers to try for `model`: all of them for the `anyModel` alias,
    /// the one listing it otherwise. `None` for an unknown model.
    fn chain_for(&self, model: &str) -> Option<(Mode, Vec<&DecisionProviderState>)> {
        if model == self.any_model {
            return Some((Mode::Any, self.providers.iter().collect()));
        }
        let provider = self
            .providers
            .iter()
            .find(|provider| provider.model == model)?;
        Some((Mode::Specific, vec![provider]))
    }

    /// The `anyModel` alias and every provider model, for the `404` message.
    fn known_models(&self) -> Vec<&str> {
        std::iter::once(self.any_model.as_str())
            .chain(
                self.providers
                    .iter()
                    .map(|provider| provider.model.as_str()),
            )
            .collect()
    }
}

/// How the request's `model` selected the chain; logged as `mode`.
#[derive(Clone, Copy)]
enum Mode {
    Any,
    Specific,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Any => "any",
            Mode::Specific => "specific",
        }
    }
}

/// A request body that passed validation.
struct ParsedRequest {
    model: String,
    body: Map<String, Value>,
}

pub(super) async fn handle_decisions(
    State(state): State<Arc<ProxyState>>,
    request: Request,
) -> Response {
    let timings = ExchangeTimings::start();
    let started = Instant::now();
    let (parts, body) = request.into_parts();

    let raw = match axum::body::to_bytes(body, MAX_REQUEST_BODY_BYTES).await {
        Ok(raw) => raw,
        Err(err) => {
            let message = format!("failed to read request body: {err}");
            // Nothing was received whole, so there is no row to complete.
            return reject(
                &timings,
                None,
                StatusCode::BAD_REQUEST,
                "unreadable body",
                &message,
            )
            .await;
        }
    };
    timings.mark_body_read();
    // Start logging before validation and forwarding, so a request the proxy
    // rejects, or one that never completes, still leaves its row.
    let log = match &state.logging {
        Some(db) => {
            start_decision_logging(Arc::clone(db), parts.uri.path(), &raw, &timings).await
        }
        None => None,
    };
    timings.mark_db_record();
    let parsed = match parse_request(&raw) {
        Ok(parsed) => parsed,
        Err(message) => {
            return reject(&timings, log, StatusCode::BAD_REQUEST, "invalid body", &message).await
        }
    };
    let Some(decisions) = state.decisions.as_ref() else {
        return reject(
            &timings,
            log,
            StatusCode::INTERNAL_SERVER_ERROR,
            "not configured",
            "decisions endpoint is not configured",
        )
        .await;
    };
    let (mode, chain) = match decisions.chain_for(&parsed.model) {
        Some(chain) => chain,
        None => {
            let known = decisions.known_models().join(", ");
            let message = format!("unknown model {:?}; known models: {known}", parsed.model);
            return reject(&timings, log, StatusCode::NOT_FOUND, "unknown model", &message).await;
        }
    };
    let names: Vec<&str> = chain
        .iter()
        .map(|provider| provider.name.as_str())
        .collect();
    tracing::info!(
        model = %parsed.model,
        mode = mode.as_str(),
        chain = %names.join(", "),
        "decisions request"
    );

    let mut attempted: u32 = 0;
    let mut last: Option<Attempt> = None;
    let mut last_client_error: Option<Attempt> = None;
    for provider in chain {
        let attempt_started = Instant::now();
        let attempt = try_provider(
            &state,
            decisions.response_timeout,
            provider,
            &parts.headers,
            &parsed.body,
            &timings,
        )
        .await;
        attempted += 1;
        if let AttemptOutcome::Success { body } = &attempt.outcome {
            tracing::info!(
                provider = %provider.name,
                attempts = attempted,
                elapsed_ms = millis(started.elapsed()),
                "decisions request served"
            );
            let reply = Reply {
                status: StatusCode::OK,
                body: normalized_success(body.clone(), &provider.name, generate_id()),
                provider: Some(provider.name.clone()),
                headers: attempt.headers,
            };
            return respond(reply, attempted, &timings, log).await;
        }
        tracing::warn!(
            provider = %attempt.provider,
            outcome = %attempt.outcome,
            elapsed_ms = millis(attempt_started.elapsed()),
            "decisions attempt failed"
        );
        // A 4xx is kept apart: it becomes the answer when no provider succeeds.
        let is_client_error = matches!(
            &attempt.outcome,
            AttemptOutcome::Http { status, .. } if status.is_client_error()
        );
        if is_client_error {
            last_client_error = Some(attempt.clone());
        }
        last = Some(attempt);
    }
    let reply = failure_reply(
        last_client_error.or(last),
        attempted,
        decisions.response_timeout,
        started.elapsed(),
    );
    respond(reply, attempted, &timings, log).await
}

/// The request body: a JSON object with a string `model`.
fn parse_request(raw: &[u8]) -> Result<ParsedRequest, String> {
    let parsed: Value = serde_json::from_slice(raw)
        .map_err(|err| format!("request body is not valid JSON: {err}"))?;
    let Value::Object(body) = parsed else {
        return Err("request body must be a JSON object".to_string());
    };
    let Some(model) = body.get("model").and_then(Value::as_str) else {
        return Err("request body must carry a string `model` field".to_string());
    };
    Ok(ParsedRequest {
        model: model.to_string(),
        body,
    })
}

/// `dec-<unix nanoseconds>-<sequence>`: the `id` of an upstream answer that
/// came without one.
fn generate_id() -> String {
    let nanos = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
    let sequence = REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("dec-{nanos}-{sequence}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_ids_are_prefixed_and_unique() {
        let first = generate_id();
        let second = generate_id();
        for id in [&first, &second] {
            let mut parts = id.split('-');
            assert_eq!(parts.next(), Some("dec"));
            for number in parts {
                assert!(
                    number.parse::<u64>().is_ok(),
                    "{id}: nanoseconds and sequence are numeric"
                );
            }
        }
        assert_ne!(first, second);
    }
}
