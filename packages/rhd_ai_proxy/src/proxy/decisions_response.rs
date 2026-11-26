//! Pure classification and normalization of Decisions responses: what one
//! upstream answer is worth to the provider chain, and what the client gets.

use std::fmt;

use axum::http::StatusCode;
use serde_json::{json, Value};

/// What one provider attempt produced.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum AttemptOutcome {
    /// A `2xx` whose (unwrapped) body is an object with an `answers` object.
    Success { body: Value },
    /// A non-`2xx` response. `body` is the parsed (and unwrapped) JSON, or the
    /// raw text as a string value when the body is not JSON.
    Http { status: StatusCode, body: Value },
    /// A `2xx` without a valid decisions payload.
    Invalid,
    /// No response headers within the timeout.
    Timeout,
    /// The exchange broke off (connection error, failed body stream) or the
    /// body exceeded the size limit. Carries the reason; never body content.
    Transport(String),
}

impl AttemptOutcome {
    /// Short label for the logs; `Display` without the transport reason.
    pub(super) fn label(&self) -> &'static str {
        match self {
            AttemptOutcome::Success { .. } => "success",
            AttemptOutcome::Http { .. } => "http",
            AttemptOutcome::Invalid => "invalid",
            AttemptOutcome::Timeout => "timeout",
            AttemptOutcome::Transport(_) => "transport",
        }
    }
}

/// Never contains request or response bodies.
impl fmt::Display for AttemptOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AttemptOutcome::Http { status, .. } => write!(f, "http {}", status.as_u16()),
            AttemptOutcome::Transport(reason) => write!(f, "transport: {reason}"),
            other => f.write_str(other.label()),
        }
    }
}

/// Turns an upstream response into an [`AttemptOutcome`].
///
/// The body is parsed as JSON; a body that is not JSON becomes a string value
/// on non-`2xx` and is `Invalid` on `2xx`. When `unwrap` is set and the value
/// is an object with that key, the key's value takes its place (on errors as
/// well, so an enveloped error is reported like a plain one). `2xx` is a
/// [`AttemptOutcome::Success`] only if the result is an object with an
/// `answers` object; every other `2xx` is `Invalid`.
pub(super) fn classify_upstream(
    status: StatusCode,
    raw: &[u8],
    unwrap: Option<&str>,
) -> AttemptOutcome {
    let Ok(parsed) = serde_json::from_slice::<Value>(raw) else {
        return if status.is_success() {
            AttemptOutcome::Invalid
        } else {
            let text = String::from_utf8_lossy(raw).into_owned();
            AttemptOutcome::Http {
                status,
                body: Value::String(text),
            }
        };
    };
    let body = unwrap_value(parsed, unwrap);
    if !status.is_success() {
        return AttemptOutcome::Http { status, body };
    }
    let has_answers = body.get("answers").is_some_and(Value::is_object);
    if has_answers {
        AttemptOutcome::Success { body }
    } else {
        AttemptOutcome::Invalid
    }
}

/// The value under `key` when the body is an object that has it; the body
/// itself otherwise.
fn unwrap_value(body: Value, key: Option<&str>) -> Value {
    let Some(key) = key else {
        return body;
    };
    match body {
        Value::Object(mut object) => match object.remove(key) {
            Some(inner) => inner,
            None => Value::Object(object),
        },
        other => other,
    }
}

/// A success body with `id` and `provider` filled in where missing.
/// `model`, `answers` and `usage` are never touched.
pub(super) fn normalized_success(mut body: Value, provider: &str, id: String) -> Value {
    if let Some(object) = body.as_object_mut() {
        object.entry("id").or_insert_with(|| Value::String(id));
        object
            .entry("provider")
            .or_insert_with(|| Value::String(provider.to_string()));
    }
    body
}

/// An error body in the proxy's error shape.
///
/// Unchanged when the body is an object that already has an `error` key;
/// anything else is wrapped as `error.upstream`.
pub(super) fn normalized_error(status: StatusCode, body: &Value) -> Value {
    match body {
        Value::Object(object) if object.contains_key("error") => body.clone(),
        _ => json!({
            "error": {
                "code": status.as_u16(),
                "message": status.canonical_reason().unwrap_or("Upstream Error"),
                "upstream": body,
            }
        }),
    }
}

/// `{"error": {"code": <status>, "message": <message>}}` for errors the proxy
/// produces itself.
pub(super) fn proxy_error(status: StatusCode, message: impl Into<String>) -> Value {
    json!({"error": {"code": status.as_u16(), "message": message.into()}})
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: StatusCode = StatusCode::OK;
    const BAD_REQUEST: StatusCode = StatusCode::BAD_REQUEST;

    fn answer() -> Value {
        json!({"answers": {"refund": {"noul": 0.8}}, "model": "m", "usage": {"input_tokens": 3}})
    }

    fn success(body: &Value) -> AttemptOutcome {
        AttemptOutcome::Success { body: body.clone() }
    }

    fn http(status: StatusCode, body: Value) -> AttemptOutcome {
        AttemptOutcome::Http { status, body }
    }

    // ─── classify_upstream ───

    #[test]
    fn classifies_2xx_with_answers_object_as_success() {
        let outcome = classify_upstream(OK, answer().to_string().as_bytes(), None);
        assert_eq!(outcome, success(&answer()));
        assert_eq!(
            classify_upstream(StatusCode::CREATED, answer().to_string().as_bytes(), None),
            success(&answer()),
            "every 2xx counts"
        );
    }

    #[test]
    fn classifies_2xx_without_answers_as_invalid() {
        let cases = [
            json!({"choices": [{"message": {"content": "not a decision"}}]}),
            json!({"answers": [{"not": "an object"}]}),
            json!({"answers": null}),
            json!({}),
            json!(["not", "an object"]),
            json!("a string"),
        ];
        for body in cases {
            assert_eq!(
                classify_upstream(OK, body.to_string().as_bytes(), None),
                AttemptOutcome::Invalid,
                "{body}"
            );
        }
    }

    #[test]
    fn classifies_2xx_without_json_body_as_invalid() {
        for raw in ["", "not json", "<html>upstream</html>"] {
            assert_eq!(
                classify_upstream(OK, raw.as_bytes(), None),
                AttemptOutcome::Invalid
            );
        }
    }

    #[test]
    fn classifies_non_2xx_as_http_with_the_parsed_body() {
        let body = json!({"detail": "bad question"});
        let outcome = classify_upstream(BAD_REQUEST, body.to_string().as_bytes(), None);
        assert_eq!(outcome, http(BAD_REQUEST, body));
        let list = json!([1, 2]);
        let outcome = classify_upstream(
            StatusCode::INTERNAL_SERVER_ERROR,
            list.to_string().as_bytes(),
            None,
        );
        assert_eq!(outcome, http(StatusCode::INTERNAL_SERVER_ERROR, list));
    }

    #[test]
    fn classifies_non_2xx_without_json_body_as_http_with_the_text() {
        let raw = "404 page not found\n";
        let outcome = classify_upstream(StatusCode::NOT_FOUND, raw.as_bytes(), None);
        assert_eq!(
            outcome,
            http(StatusCode::NOT_FOUND, Value::String(raw.to_string()))
        );
    }

    #[test]
    fn unwraps_enveloped_payload_on_2xx_and_on_errors() {
        let envelope = json!({"response": answer(), "elapsed_ms": 12});
        let outcome = classify_upstream(OK, envelope.to_string().as_bytes(), Some("response"));
        assert_eq!(outcome, success(&answer()), "the envelope keys are dropped");

        let envelope = json!({"response": {"detail": "invalid state"}});
        let outcome = classify_upstream(
            BAD_REQUEST,
            envelope.to_string().as_bytes(),
            Some("response"),
        );
        assert_eq!(
            outcome,
            http(BAD_REQUEST, json!({"detail": "invalid state"}))
        );
    }

    #[test]
    fn keeps_the_body_when_the_unwrap_key_is_missing() {
        // 2xx: the untouched envelope has no `answers`, so it is not an answer.
        let envelope = json!({"result": answer()});
        let outcome = classify_upstream(OK, envelope.to_string().as_bytes(), Some("response"));
        assert_eq!(outcome, AttemptOutcome::Invalid);

        // Error: the body is kept as is, envelope included.
        let envelope = json!({"detail": "no envelope here"});
        let outcome = classify_upstream(
            BAD_REQUEST,
            envelope.to_string().as_bytes(),
            Some("response"),
        );
        assert_eq!(outcome, http(BAD_REQUEST, envelope.clone()));
        let text = classify_upstream(BAD_REQUEST, b"plain text", Some("response"));
        assert_eq!(text, http(BAD_REQUEST, json!("plain text")));
    }

    #[test]
    fn does_not_unwrap_a_non_object_body() {
        let list = json!(["x"]);
        let outcome = classify_upstream(OK, list.to_string().as_bytes(), Some("response"));
        assert_eq!(outcome, AttemptOutcome::Invalid);
        let outcome = classify_upstream(BAD_REQUEST, list.to_string().as_bytes(), Some("response"));
        assert_eq!(outcome, http(BAD_REQUEST, list));
    }

    // ─── normalized_success ───

    #[test]
    fn success_fills_in_missing_id_and_provider() {
        let body = normalized_success(answer(), "alpha", "dec-1-0".to_string());
        assert_eq!(body["id"], "dec-1-0");
        assert_eq!(body["provider"], "alpha");
        assert_eq!(body["answers"], answer()["answers"]);
        assert_eq!(body["model"], "m");
        assert_eq!(body["usage"], answer()["usage"]);
        assert_eq!(body.as_object().unwrap().len(), 5);
    }

    #[test]
    fn success_keeps_upstream_id_and_provider() {
        let mut upstream = answer();
        upstream["id"] = json!("gen-upstream");
        upstream["provider"] = json!("ExampleProvider");
        let body = normalized_success(upstream.clone(), "alpha", "dec-1-0".to_string());
        assert_eq!(body, upstream);
    }

    #[test]
    fn success_leaves_a_non_object_untouched() {
        let body = normalized_success(json!(["x"]), "alpha", "dec-1-0".to_string());
        assert_eq!(body, json!(["x"]));
    }

    // ─── normalized_error ───

    #[test]
    fn error_with_error_key_passes_unchanged() {
        let upstream = json!({"error": {"message": "rate limited", "type": "rate_limit_error"}});
        assert_eq!(
            normalized_error(StatusCode::TOO_MANY_REQUESTS, &upstream),
            upstream
        );
        let string_error = json!({"error": "plain text", "extra": 1});
        assert_eq!(normalized_error(BAD_REQUEST, &string_error), string_error);
    }

    #[test]
    fn error_without_error_key_is_wrapped() {
        let body = normalized_error(BAD_REQUEST, &json!({"detail": "bad question"}));
        assert_eq!(
            body,
            json!({"error": {"code": 400, "message": "Bad Request", "upstream": {"detail": "bad question"}}})
        );
    }

    #[test]
    fn error_wraps_arrays_and_text() {
        let body = normalized_error(BAD_REQUEST, &json!([1, 2]));
        assert_eq!(body["error"]["upstream"], json!([1, 2]));
        assert_eq!(body["error"]["code"], 400);
        let body = normalized_error(StatusCode::NOT_FOUND, &json!("404 page not found\n"));
        assert_eq!(
            body,
            json!({"error": {"code": 404, "message": "Not Found", "upstream": "404 page not found\n"}})
        );
    }

    #[test]
    fn error_message_falls_back_for_unknown_status() {
        let status = StatusCode::from_u16(599).unwrap();
        let body = normalized_error(status, &json!({}));
        assert_eq!(body["error"]["code"], 599);
        assert_eq!(body["error"]["message"], "Upstream Error");
    }

    // ─── proxy_error ───

    #[test]
    fn proxy_error_has_the_error_shape_without_upstream() {
        assert_eq!(
            proxy_error(
                StatusCode::GATEWAY_TIMEOUT,
                "no provider answered".to_string()
            ),
            json!({"error": {"code": 504, "message": "no provider answered"}})
        );
    }

    // ─── Display ───

    #[test]
    fn display_never_contains_body_content() {
        let secret = json!({"answers": {"secret": "body text"}, "detail": "body text"});
        assert_eq!(
            AttemptOutcome::Success {
                body: secret.clone()
            }
            .to_string(),
            "success"
        );
        assert_eq!(
            AttemptOutcome::Http {
                status: BAD_REQUEST,
                body: secret
            }
            .to_string(),
            "http 400"
        );
        assert_eq!(AttemptOutcome::Invalid.to_string(), "invalid");
        assert_eq!(AttemptOutcome::Timeout.to_string(), "timeout");
        assert_eq!(
            AttemptOutcome::Transport("connection refused".to_string()).to_string(),
            "transport: connection refused"
        );
    }
}
