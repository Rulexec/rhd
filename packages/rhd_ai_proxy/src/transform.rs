//! Request body transformation: per-model `extraBody` injection and the
//! timeout-retry "Continue" nudge.

use std::collections::HashMap;

use serde_json::Value;

use crate::config::ModelConfig;

/// Strips a leading `/v1` segment so the remainder can be appended to the target base path.
///
/// `/v1/chat/completions` -> `/chat/completions`; `/chat/completions` -> `/chat/completions`.
pub fn normalize_path(path: &str) -> String {
    let trimmed = path.trim_start_matches('/');
    let without_prefix: &str = if trimmed == "v1" || trimmed.starts_with("v1/") {
        trimmed[2..].trim_start_matches('/')
    } else {
        trimmed
    };
    format!("/{}", without_prefix)
}

/// True for OpenAI-compatible completion endpoints (`/chat/completions`, `/completions`).
pub fn is_completions_path(path: &str) -> bool {
    path.ends_with("/completions")
}

/// Outcome of [`inject_extra_body`].
#[derive(Debug)]
pub struct TransformOutcome {
    /// Body to forward to the target.
    pub body: Vec<u8>,
    /// Set when the matched model's `extraBody` was merged into the body.
    pub injected_model: Option<String>,
}

fn unchanged(body: &[u8]) -> TransformOutcome {
    TransformOutcome {
        body: body.to_vec(),
        injected_model: None,
    }
}

/// Merges the matching model's `extraBody` keys into the top level of a completions request body.
///
/// Returns the original bytes unchanged when the path is not a completions endpoint, the body is
/// not a JSON object, the `model` field is missing or unconfigured, or `extraBody` is empty.
pub fn inject_extra_body(
    normalized_path: &str,
    body: &[u8],
    models: &HashMap<String, ModelConfig>,
) -> TransformOutcome {
    if models.is_empty() || !is_completions_path(normalized_path) {
        return unchanged(body);
    }
    let Ok(Value::Object(mut parsed)) = serde_json::from_slice::<Value>(body) else {
        return unchanged(body);
    };
    let Some(model) = parsed
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return unchanged(body);
    };
    let Some(model_config) = models.get(&model) else {
        return unchanged(body);
    };
    if model_config.extra_body.is_empty() {
        return unchanged(body);
    }
    for (key, value) in &model_config.extra_body {
        parsed.insert(key.clone(), value.clone());
    }
    match serde_json::to_vec(&Value::Object(parsed)) {
        Ok(forwarded) => TransformOutcome {
            body: forwarded,
            injected_model: Some(model),
        },
        Err(_) => unchanged(body),
    }
}

/// Appends the timeout-retry "Continue" nudge to a completions request body:
/// a trailing `{"role": "user", "content": "Continue"}` message whose content
/// gains one extra space per attempt beyond the first retry (attempt 2 →
/// `Continue`, attempt 3 → `Continue ` with one trailing space, ...), making
/// every retry body byte-distinct while staying semantically near-noop for
/// the model. Always derived from the given body — never stacked.
///
/// Returns the original bytes unchanged whenever the nudge does not apply:
/// `attempt < 2`, the body is not a JSON object with a non-empty `messages`
/// array (covers legacy `/completions` `prompt` bodies), the last message
/// carries a non-empty `tool_calls` array (strict providers reject a user
/// message after unanswered tool calls), or re-serialization fails.
pub fn append_continue_message(body: &[u8], attempt: u32) -> Vec<u8> {
    if attempt < 2 {
        return body.to_vec();
    }
    let Ok(Value::Object(mut parsed)) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(messages) = parsed.get_mut("messages").and_then(Value::as_array_mut) else {
        return body.to_vec();
    };
    if messages.is_empty() {
        return body.to_vec();
    }
    let pending_tool_calls = messages
        .last()
        .and_then(|last| last.get("tool_calls"))
        .and_then(Value::as_array)
        .is_some_and(|calls| !calls.is_empty());
    if pending_tool_calls {
        return body.to_vec();
    }
    let content = format!("Continue{}", " ".repeat(attempt as usize - 2));
    messages.push(serde_json::json!({"role": "user", "content": content}));
    serde_json::to_vec(&Value::Object(parsed)).unwrap_or_else(|_| body.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn models_with(model: &str, extra_body: Value) -> HashMap<String, ModelConfig> {
        let extra: serde_json::Map<String, Value> = serde_json::from_value(extra_body).unwrap();
        HashMap::from([(model.to_string(), ModelConfig { extra_body: extra })])
    }

    #[test]
    fn normalize_path_strips_v1_prefix() {
        assert_eq!(normalize_path("/v1/chat/completions"), "/chat/completions");
        assert_eq!(normalize_path("/chat/completions"), "/chat/completions");
        assert_eq!(normalize_path("/v1"), "/");
        assert_eq!(normalize_path("/v1/models"), "/models");
        assert_eq!(normalize_path("/v1foo/bar"), "/v1foo/bar");
        assert_eq!(normalize_path("/"), "/");
    }

    #[test]
    fn injects_extra_body_at_top_level() {
        let models = models_with(
            "gpt-4o",
            json!({"provider": {"sort": "throughput", "max_price": {"prompt": 1, "completion": 2}}}),
        );
        let body = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "Hello"}]});
        let outcome = inject_extra_body("/chat/completions", body.to_string().as_bytes(), &models);
        assert_eq!(outcome.injected_model.as_deref(), Some("gpt-4o"));
        let parsed: Value = serde_json::from_slice(&outcome.body).unwrap();
        assert_eq!(parsed["model"], "gpt-4o");
        assert_eq!(parsed["messages"][0]["content"], "Hello");
        assert_eq!(parsed["provider"]["sort"], "throughput");
        assert_eq!(parsed["provider"]["max_price"]["prompt"], 1);
        assert_eq!(parsed["provider"]["max_price"]["completion"], 2);
    }

    #[test]
    fn preserves_unknown_body_fields() {
        let models = models_with("gpt-4o", json!({"provider": {"sort": "latency"}}));
        let body = json!({"model": "gpt-4o", "temperature": 0.7, "max_tokens": 100});
        let outcome = inject_extra_body("/chat/completions", body.to_string().as_bytes(), &models);
        assert_eq!(outcome.injected_model.as_deref(), Some("gpt-4o"));
        let parsed: Value = serde_json::from_slice(&outcome.body).unwrap();
        assert_eq!(parsed["temperature"], 0.7);
        assert_eq!(parsed["max_tokens"], 100);
        assert_eq!(parsed["provider"]["sort"], "latency");
    }

    #[test]
    fn leaves_non_matching_model_unchanged() {
        let models = models_with("z-ai/glm-5.3", json!({"provider": {"sort": "throughput"}}));
        let body = json!({"model": "gpt-4o", "messages": []});
        let original = body.to_string().into_bytes();
        let outcome = inject_extra_body("/chat/completions", &original, &models);
        assert_eq!(outcome.body, original);
        assert_eq!(outcome.injected_model, None);
    }

    #[test]
    fn leaves_non_completions_path_unchanged() {
        let models = models_with("gpt-4o", json!({"provider": {"sort": "throughput"}}));
        let body = json!({"model": "gpt-4o"});
        let original = body.to_string().into_bytes();
        let outcome = inject_extra_body("/models", &original, &models);
        assert_eq!(outcome.body, original);
        assert_eq!(outcome.injected_model, None);
    }

    #[test]
    fn leaves_invalid_json_unchanged() {
        let models = models_with("gpt-4o", json!({"provider": {}}));
        let original = b"not json".to_vec();
        let outcome = inject_extra_body("/chat/completions", &original, &models);
        assert_eq!(outcome.body, original);
        assert_eq!(outcome.injected_model, None);
    }

    #[test]
    fn leaves_json_array_unchanged() {
        let models = models_with("gpt-4o", json!({"provider": {}}));
        let original = b"[1,2,3]".to_vec();
        let outcome = inject_extra_body("/chat/completions", &original, &models);
        assert_eq!(outcome.body, original);
        assert_eq!(outcome.injected_model, None);
    }

    #[test]
    fn leaves_body_without_model_field_unchanged() {
        let models = models_with("gpt-4o", json!({"provider": {}}));
        let original = json!({"messages": []}).to_string().into_bytes();
        let outcome = inject_extra_body("/chat/completions", &original, &models);
        assert_eq!(outcome.body, original);
        assert_eq!(outcome.injected_model, None);
    }

    #[test]
    fn empty_extra_body_is_noop() {
        let models = models_with("gpt-4o", json!({}));
        let original = json!({"model": "gpt-4o", "messages": []}).to_string().into_bytes();
        let outcome = inject_extra_body("/chat/completions", &original, &models);
        assert_eq!(outcome.body, original);
        assert_eq!(outcome.injected_model, None);
    }

    #[test]
    fn no_models_configured_is_noop() {
        let original = json!({"model": "gpt-4o"}).to_string().into_bytes();
        let outcome = inject_extra_body("/chat/completions", &original, &HashMap::new());
        assert_eq!(outcome.body, original);
        assert_eq!(outcome.injected_model, None);
    }

    // ─── append_continue_message ───

    fn chat_body() -> Vec<u8> {
        json!({
            "model": "gpt-4o",
            "stream": true,
            "temperature": 0.7,
            "messages": [
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": "hello"}
            ]
        })
        .to_string()
        .into_bytes()
    }

    fn parse(value: &[u8]) -> Value {
        serde_json::from_slice(value).unwrap()
    }

    #[test]
    fn first_retry_appends_plain_continue() {
        let nudged = parse(&append_continue_message(&chat_body(), 2));
        assert_eq!(
            nudged["messages"].as_array().unwrap().last().unwrap(),
            &json!({"role": "user", "content": "Continue"})
        );
    }

    #[test]
    fn later_retries_gain_one_space_per_attempt() {
        let nudged = parse(&append_continue_message(&chat_body(), 3));
        assert_eq!(nudged["messages"][2]["content"], "Continue ");
        let nudged = parse(&append_continue_message(&chat_body(), 4));
        assert_eq!(nudged["messages"][2]["content"], "Continue  ");
    }

    #[test]
    fn nudge_appends_exactly_one_message_and_preserves_other_fields() {
        let original = parse(&chat_body());
        let nudged = parse(&append_continue_message(&chat_body(), 3));
        let original_messages = original["messages"].as_array().unwrap();
        let nudged_messages = nudged["messages"].as_array().unwrap();
        assert_eq!(nudged_messages.len(), original_messages.len() + 1);
        assert_eq!(&nudged_messages[..original_messages.len()], original_messages);
        assert_eq!(nudged["model"], original["model"]);
        assert_eq!(nudged["stream"], original["stream"]);
        assert_eq!(nudged["temperature"], original["temperature"]);
    }

    #[test]
    fn original_attempt_is_never_nudged() {
        let original = chat_body();
        assert_eq!(append_continue_message(&original, 1), original);
    }

    #[test]
    fn tool_calls_tail_skips_nudge() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "call_1", "type": "function",
                     "function": {"name": "f", "arguments": "{}"}}
                ]}
            ]
        })
        .to_string()
        .into_bytes();
        assert_eq!(append_continue_message(&body, 2), body);
    }

    #[test]
    fn empty_tool_calls_tail_is_nudged() {
        let nudged = parse(&append_continue_message(
            &json!({
                "model": "gpt-4o",
                "messages": [
                    {"role": "user", "content": "hi"},
                    {"role": "assistant", "content": "done", "tool_calls": []}
                ]
            })
            .to_string()
            .into_bytes(),
            2,
        ));
        assert_eq!(nudged["messages"][2]["content"], "Continue");
    }

    #[test]
    fn prompt_body_without_messages_is_unchanged() {
        let body = json!({"model": "gpt-4o", "prompt": "Hello"})
            .to_string()
            .into_bytes();
        assert_eq!(append_continue_message(&body, 2), body);
    }

    #[test]
    fn nudge_noop_cases_return_original_bytes() {
        let cases: Vec<Vec<u8>> = vec![
            b"not json".to_vec(),
            b"[1,2,3]".to_vec(),
            json!({"model": "gpt-4o"}).to_string().into_bytes(),
            json!({"model": "gpt-4o", "messages": []}).to_string().into_bytes(),
            json!({"model": "gpt-4o", "messages": "hi"}).to_string().into_bytes(),
        ];
        for body in cases {
            assert_eq!(append_continue_message(&body, 2), body);
        }
    }
}
