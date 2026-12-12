//! What a reply says about itself: the model that served the request, its
//! `usage`, and all other top-level / choice-level response metadata. Extracted
//! from the raw reply bytes so it persists in `requests` even after 24-hour SSE
//! pruning drops `raw.response_body`.
//!
//! Nothing is requested from the upstream to make this work: the proxy never
//! adds `usage` or `stream_options` to a request.

use serde_json::{Map, Value};

use super::sse::sse_data_payloads;

/// The `model`, `usage`, and remaining envelope metadata a reply carries.
#[derive(Debug, Default, PartialEq)]
pub struct ResponseMeta {
    /// The reply's `model`: the dated version, or the model a router / `anyModel`
    /// chain actually picked. `None` when the reply names none.
    pub model: Option<String>,
    /// The reply's `usage` object as compact JSON text; `None` when absent.
    pub usage: Option<String>,
    /// All other non-null top-level fields (`id`, `object`, `created`,
    /// `provider`, `service_tier`, `system_fingerprint`, …) plus a nested
    /// `choice` object carrying non-null fields of `choices[0]` other than
    /// `delta` / `message` / `index` (`finish_reason`, `native_finish_reason`,
    /// `logprobs`, …). `None` when empty.
    pub extra: Option<String>,
}

/// A string value; an absent or non-string value reads as absent.
pub(super) fn text_field(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_string)
}

/// A value as compact JSON text; an absent or `null` value reads as absent.
pub(super) fn json_field(value: Option<&Value>) -> Option<String> {
    match value {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.to_string()),
    }
}

/// A `usage` value as compact JSON text. Only an object counts: anything else
/// (absent, `null`, a number or a string) reads as absent.
fn usage_field(value: Option<&Value>) -> Option<String> {
    json_field(value.filter(|usage| usage.is_object()))
}

/// Copies non-null top-level metadata keys (excluding `choices`, `model`,
/// `usage`) and non-null `choices[0]` metadata keys (excluding `delta`,
/// `message`, `index`) into `top` and `choice` (last non-null value wins).
fn collect_extra(
    body: &Map<String, Value>,
    top: &mut Map<String, Value>,
    choice: &mut Map<String, Value>,
) {
    for (key, value) in body {
        if !matches!(key.as_str(), "choices" | "model" | "usage") && !value.is_null() {
            top.insert(key.clone(), value.clone());
        }
    }
    let Some(first_choice) = body
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(Value::as_object)
    else {
        return;
    };
    for (key, value) in first_choice {
        if !matches!(key.as_str(), "delta" | "message" | "index") && !value.is_null() {
            choice.insert(key.clone(), value.clone());
        }
    }
}

/// Builds the compact JSON string for [`ResponseMeta::extra`], or `None` when
/// no extra metadata was collected.
fn finalize_extra(mut top: Map<String, Value>, choice: Map<String, Value>) -> Option<String> {
    if !choice.is_empty() {
        top.insert("choice".to_string(), Value::Object(choice));
    }
    (!top.is_empty()).then(|| Value::Object(top).to_string())
}

/// [`ResponseMeta`] of a JSON body (a non-streaming completion or a Decisions
/// reply). Anything missing, of another shape or in a non-JSON body reads as
/// absent.
pub fn response_meta_json(raw: &[u8]) -> ResponseMeta {
    let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(raw) else {
        return ResponseMeta::default();
    };
    let mut top = Map::new();
    let mut choice = Map::new();
    collect_extra(&body, &mut top, &mut choice);
    ResponseMeta {
        model: text_field(body.get("model")),
        usage: usage_field(body.get("usage")),
        extra: finalize_extra(top, choice),
    }
}

/// [`ResponseMeta`] of a chat-completions SSE stream (its concatenated bytes).
///
/// `model` is the first one a chunk names; `usage` is the last one a chunk
/// carries; `extra` keeps the last non-null value of every other top-level and
/// `choices[0]` metadata key across all chunks. Unparsable chunks are skipped.
pub fn response_meta_sse(raw: &[u8]) -> ResponseMeta {
    let text = String::from_utf8_lossy(raw);
    let mut meta = ResponseMeta::default();
    let mut top = Map::new();
    let mut choice = Map::new();
    for payload in sse_data_payloads(&text) {
        let Ok(Value::Object(body)) = serde_json::from_str::<Value>(&payload) else {
            continue;
        };
        if meta.model.is_none() {
            meta.model = text_field(body.get("model"));
        }
        if let Some(usage) = usage_field(body.get("usage")) {
            meta.usage = Some(usage);
        }
        collect_extra(&body, &mut top, &mut choice);
    }
    meta.extra = finalize_extra(top, choice);
    meta
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ─── response_meta_json ───

    #[test]
    fn json_meta_reads_the_model_usage_and_extra_metadata() {
        let reply = json!({
            "id": "chatcmpl-1",
            "object": "chat.completion",
            "created": 1797108764,
            "model": "gpt-4o-2024-08-06",
            "service_tier": "default",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop",
                "native_finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 12, "completion_tokens": 3, "total_tokens": 15, "cost": 0.000042}
        });
        let meta = response_meta_json(reply.to_string().as_bytes());
        assert_eq!(meta.model.as_deref(), Some("gpt-4o-2024-08-06"));
        assert_eq!(meta.usage, Some(reply["usage"].to_string()));
        let extra: Value = serde_json::from_str(&meta.extra.unwrap()).unwrap();
        assert_eq!(
            extra,
            json!({
                "id": "chatcmpl-1",
                "object": "chat.completion",
                "created": 1797108764,
                "service_tier": "default",
                "choice": {"finish_reason": "stop", "native_finish_reason": "stop"}
            })
        );
    }

    #[test]
    fn json_meta_keeps_the_decisions_usage_shape() {
        let usage =
            json!({"input_tokens": 475, "output_tokens": 74, "cost": 0.00001995, "is_byok": false});
        let reply = json!({"model": "typesafe/jev-1.14", "answers": {}, "usage": usage});
        assert_eq!(
            response_meta_json(reply.to_string().as_bytes()).usage,
            Some(usage.to_string())
        );
    }

    #[test]
    fn json_meta_treats_missing_null_and_off_shape_fields_as_absent() {
        for reply in [
            json!({"choices": []}),
            json!({"model": null, "usage": null}),
            json!({"model": 7, "usage": "many"}),
        ] {
            assert_eq!(
                response_meta_json(reply.to_string().as_bytes()),
                ResponseMeta::default(),
                "{reply}"
            );
        }
    }

    #[test]
    fn json_meta_reads_no_usage_from_one_that_is_not_an_object() {
        for usage in [json!([1, 2]), json!(15), json!("many")] {
            let reply = json!({"model": "m", "usage": usage});
            let meta = response_meta_json(reply.to_string().as_bytes());
            assert_eq!(meta.usage, None, "{usage}");
            assert_eq!(meta.model.as_deref(), Some("m"), "{usage}");
        }
    }

    #[test]
    fn json_meta_reads_nothing_from_a_non_object_or_non_json_body() {
        for raw in ["not json", "", "[1,2]", "\"text\""] {
            assert_eq!(
                response_meta_json(raw.as_bytes()),
                ResponseMeta::default(),
                "{raw:?}"
            );
        }
    }

    // ─── response_meta_sse ───

    #[test]
    fn sse_meta_reads_model_final_usage_and_extra_metadata() {
        let sse = concat!(
            "data: {\"id\":\"1\",\"created\":10,\"model\":\"openrouter/auto\",\"provider\":\"CoreWeave\",\"service_tier\":null,\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"1\",\"created\":10,\"model\":\"openrouter/auto\",\"provider\":\"CoreWeave\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"}}]}\n\n",
            "data: {\"id\":\"1\",\"created\":10,\"model\":\"openrouter/auto\",\"provider\":\"Other\",\"service_tier\":\"scale\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\",\"native_finish_reason\":\"stop\"}]}\n\n",
            "data: {\"id\":\"1\",\"created\":10,\"model\":\"openrouter/auto\",\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1,\"total_tokens\":6,\"prompt_tokens_details\":{\"cached_tokens\":4},\"cost\":0.00001}}\n\n",
            "data: [DONE]\n\n",
        );
        let meta = response_meta_sse(sse.as_bytes());
        assert_eq!(meta.model.as_deref(), Some("openrouter/auto"));
        let usage = json!({
            "prompt_tokens": 5,
            "completion_tokens": 1,
            "total_tokens": 6,
            "prompt_tokens_details": {"cached_tokens": 4},
            "cost": 0.00001
        });
        assert_eq!(meta.usage, Some(usage.to_string()));
        let extra: Value = serde_json::from_str(&meta.extra.unwrap()).unwrap();
        assert_eq!(
            extra,
            json!({
                "id": "1",
                "created": 10,
                "provider": "Other",
                "service_tier": "scale",
                "choice": {"finish_reason": "stop", "native_finish_reason": "stop"}
            })
        );
    }

    #[test]
    fn sse_meta_keeps_the_last_usage_a_stream_reports() {
        let sse = concat!(
            "data: {\"model\":\"m\",\"choices\":[],\"usage\":{\"completion_tokens\":1}}\n\n",
            "data: {\"model\":\"m\",\"choices\":[],\"usage\":{\"completion_tokens\":2}}\n\n",
        );
        let last = json!({"completion_tokens": 2});
        assert_eq!(
            response_meta_sse(sse.as_bytes()).usage,
            Some(last.to_string())
        );
    }

    #[test]
    fn sse_meta_without_a_usage_chunk_has_no_usage_or_extra() {
        let sse = concat!(
            "data: {\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"}}]}\n\n",
            "data: [DONE]\n\n",
        );
        let meta = response_meta_sse(sse.as_bytes());
        assert_eq!(meta.model.as_deref(), Some("m"));
        assert_eq!(meta.usage, None);
        assert_eq!(meta.extra, None);
    }

    #[test]
    fn sse_meta_reads_nothing_from_unparseable_input() {
        for raw in [
            "",
            "plain text body",
            "data: not json\n\n",
            "data: {\"choices\":[]}\n\n",
        ] {
            assert_eq!(
                response_meta_sse(raw.as_bytes()),
                ResponseMeta::default(),
                "{raw:?}"
            );
        }
    }
}
