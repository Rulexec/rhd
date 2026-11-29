//! What a reply says about itself: the model that served the request and its
//! `usage`. Extracted from the raw reply bytes so it can be stored in its own
//! columns (`response_model`, `usage`) next to the requested `model`.
//!
//! Nothing is requested from the upstream to make this work: the proxy never
//! adds `usage` or `stream_options` to a request. What a reply carries is the
//! upstream's call — OpenRouter includes `usage` in every reply, a final chunk
//! on streams; an upstream following OpenAI's convention sends it on a stream
//! only when the client set `stream_options.include_usage`.

use serde_json::Value;

use super::sse::sse_data_payloads;

/// The `model` and `usage` a reply carries, both as the upstream sent them.
#[derive(Debug, Default, PartialEq)]
pub struct ResponseMeta {
    /// The reply's `model`: the dated version, or the model a router / `anyModel`
    /// chain actually picked. `None` when the reply names none.
    pub model: Option<String>,
    /// The reply's `usage` object as compact JSON text; `None` when absent.
    pub usage: Option<String>,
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
/// (absent, `null`, a number or a string) reads as absent, since there is
/// nothing to read a token count or a cost from.
fn usage_field(value: Option<&Value>) -> Option<String> {
    json_field(value.filter(|usage| usage.is_object()))
}

/// [`ResponseMeta`] of a JSON body (a non-streaming completion or a Decisions
/// reply). Anything missing, of another shape or in a non-JSON body reads as
/// absent.
pub fn response_meta_json(raw: &[u8]) -> ResponseMeta {
    let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(raw) else {
        return ResponseMeta::default();
    };
    ResponseMeta {
        model: text_field(body.get("model")),
        usage: usage_field(body.get("usage")),
    }
}

/// [`ResponseMeta`] of a chat-completions SSE stream (its concatenated bytes).
///
/// `model` is the first one a chunk names; `usage` is the last one a chunk
/// carries, so a stream that reports it more than once ends with its final
/// figure. Unparsable chunks are skipped.
pub fn response_meta_sse(raw: &[u8]) -> ResponseMeta {
    let text = String::from_utf8_lossy(raw);
    let mut meta = ResponseMeta::default();
    for payload in sse_data_payloads(&text) {
        let Ok(value) = serde_json::from_str::<Value>(&payload) else {
            continue;
        };
        if meta.model.is_none() {
            meta.model = text_field(value.get("model"));
        }
        if let Some(usage) = usage_field(value.get("usage")) {
            meta.usage = Some(usage);
        }
    }
    meta
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ─── response_meta_json ───

    #[test]
    fn json_meta_reads_the_model_and_the_usage() {
        let reply = json!({
            "id": "chatcmpl-1",
            "model": "gpt-4o-2024-08-06",
            "choices": [],
            "usage": {"prompt_tokens": 12, "completion_tokens": 3, "total_tokens": 15, "cost": 0.000042}
        });
        let meta = response_meta_json(reply.to_string().as_bytes());
        assert_eq!(meta.model.as_deref(), Some("gpt-4o-2024-08-06"));
        // The usage object as serde_json writes it (keys sorted, its own float notation).
        assert_eq!(meta.usage, Some(reply["usage"].to_string()));
    }

    #[test]
    fn json_meta_keeps_the_decisions_usage_shape() {
        // OpenRouter's Decisions usage: input/output tokens and the exact cost.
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
        // Nothing readable in a usage of another shape: a count or a string.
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
    fn sse_meta_reads_the_model_and_the_usage_of_the_final_chunk() {
        let sse = concat!(
            "data: {\"id\":\"1\",\"model\":\"openrouter/auto\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"}}]}\n\n",
            "data: {\"id\":\"1\",\"model\":\"openrouter/auto\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"}}]}\n\n",
            "data: {\"id\":\"1\",\"model\":\"openrouter/auto\",\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1,\"total_tokens\":6,\"cost\":0.00001}}\n\n",
            "data: [DONE]\n\n",
        );
        let meta = response_meta_sse(sse.as_bytes());
        assert_eq!(meta.model.as_deref(), Some("openrouter/auto"));
        let usage =
            json!({"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6, "cost": 0.00001});
        assert_eq!(meta.usage, Some(usage.to_string()));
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
    fn sse_meta_without_a_usage_chunk_has_no_usage() {
        let sse = concat!(
            "data: {\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"}}]}\n\n",
            "data: [DONE]\n\n",
        );
        let meta = response_meta_sse(sse.as_bytes());
        assert_eq!(meta.model.as_deref(), Some("m"));
        assert_eq!(meta.usage, None);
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
