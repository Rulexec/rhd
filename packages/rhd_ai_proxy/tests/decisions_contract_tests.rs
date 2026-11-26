//! End-to-end tests for the Decisions endpoint's client contract: request
//! validation, response normalization, keys, paths and the router
//! (see plans/proxy-decisions-endpoint.md).

mod decisions_support;

use axum::http::StatusCode;
use serde_json::{json, Value};

use decisions_support::*;

const TIMEOUT_SECS: u64 = 1;

/// A two-provider proxy in front of the scripted upstream.
async fn two_provider_proxy() -> (Upstream, u16) {
    let upstream = Upstream::default();
    let addr = spawn_upstream(upstream.clone()).await;
    let providers = vec![
        provider("alpha", "model-a", "/ok"),
        provider("beta", "model-b", "/ok"),
    ];
    let port = spawn_proxy(target_base(addr), None, decisions(TIMEOUT_SECS, providers)).await;
    (upstream, port)
}

// ─── Request validation ───

#[tokio::test]
async fn unknown_model_is_404_naming_the_known_models() {
    let (upstream, port) = two_provider_proxy().await;

    let response = post_decisions(port, &request_body("no-such-model")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_no_provider(&response);
    assert_attempts(&response, 0);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["error"]["code"], 404);
    let message = error["error"]["message"].as_str().unwrap();
    for known in ["no-such-model", "any", "model-a", "model-b"] {
        assert!(
            message.contains(known),
            "the message names {known}: {message}"
        );
    }
    assert!(upstream.received().await.is_empty(), "no upstream request");
}

#[tokio::test]
async fn invalid_bodies_are_400_without_an_upstream_request() {
    let (upstream, port) = two_provider_proxy().await;

    let response = post_raw(port, "not json").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    for body in [
        json!(["not", "an object"]),
        json!({"state": "no model here"}),
        json!({"model": 7}),
    ] {
        let response = post_decisions(port, &body).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
        assert_attempts(&response, 0);
        let error: Value = response.json().await.unwrap();
        assert_eq!(error["error"]["code"], 400, "{body}");
    }
    assert!(upstream.received().await.is_empty(), "no upstream request");
}

// ─── Response normalization ───

#[tokio::test]
async fn enveloped_provider_is_unwrapped_and_completed() {
    let upstream = Upstream::default();
    let addr = spawn_upstream(upstream.clone()).await;
    let mut alpha = provider("alpha", "model-a", "/envelope");
    alpha.unwrap = Some("response".to_string());
    let port = spawn_proxy(
        target_base(addr),
        None,
        decisions(TIMEOUT_SECS, vec![alpha]),
    )
    .await;

    let response = post_decisions(port, &request_body("model-a")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_provider(&response, "alpha");
    let answer: Value = response.json().await.unwrap();
    // The envelope keys are gone; the missing `id` and `provider` are filled in.
    assert_eq!(answer["answers"]["refund"]["noul"], 0.8);
    assert_eq!(answer["provider"], "alpha");
    assert!(
        answer["id"].as_str().unwrap().starts_with("dec-"),
        "{answer}"
    );
    assert_eq!(answer.as_object().unwrap().len(), 3, "{answer}");
}

#[tokio::test]
async fn enveloped_provider_error_is_normalized() {
    let upstream = Upstream::default();
    let addr = spawn_upstream(upstream.clone()).await;
    let mut alpha = provider("alpha", "model-a", "/envelope-error");
    alpha.unwrap = Some("response".to_string());
    // A specific model never falls back, so beta is never reached.
    let providers = vec![alpha, provider("beta", "model-b", "/ok")];
    let port = spawn_proxy(target_base(addr), None, decisions(TIMEOUT_SECS, providers)).await;

    let response = post_decisions(port, &request_body("model-a")).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_no_provider(&response);
    assert_attempts(&response, 1);
    let error: Value = response.json().await.unwrap();
    assert_eq!(
        error,
        json!({"error": {"code": 400, "message": "Bad Request", "upstream": {"detail": "invalid state"}}})
    );
    assert_eq!(upstream.paths().await, ["/envelope-error"]);
}

// ─── Keys ───

#[tokio::test]
async fn provider_api_key_replaces_the_target_key_for_that_provider_only() {
    let upstream = Upstream::default();
    let addr = spawn_upstream(upstream.clone()).await;
    let mut beta = provider("beta", "model-b", "/echo-auth");
    beta.api_key = Some(ApiKey::Literal("sk-beta".to_string()));
    let providers = vec![provider("alpha", "model-a", "/echo-auth"), beta];
    let port = spawn_proxy(
        target_base(addr),
        Some("sk-target"),
        decisions(TIMEOUT_SECS, providers),
    )
    .await;

    for (model, expected) in [
        ("model-a", "Bearer sk-target"),
        ("model-b", "Bearer sk-beta"),
    ] {
        let response = post_decisions(port, &request_body(model)).await;
        let answer: Value = response.json().await.unwrap();
        assert_eq!(answer["answers"]["auth"]["token"], expected, "{model}");
    }
    let tokens: Vec<Option<String>> = upstream
        .received()
        .await
        .iter()
        .map(|captured| captured.authorization.clone())
        .collect();
    let expected = [
        Some("Bearer sk-target".to_string()),
        Some("Bearer sk-beta".to_string()),
    ];
    assert_eq!(tokens, expected);
}

#[tokio::test]
async fn client_authorization_is_forwarded_only_while_no_key_is_configured() {
    let upstream = Upstream::default();
    let addr = spawn_upstream(upstream.clone()).await;
    let providers = vec![provider("alpha", "model-a", "/echo-auth")];
    let client_header = [("authorization", "Bearer sk-client")];
    for (target_key, expected) in [
        (None, "Bearer sk-client"),
        (Some("sk-target"), "Bearer sk-target"),
    ] {
        let config = decisions(TIMEOUT_SECS, providers.clone());
        let port = spawn_proxy(target_base(addr), target_key, config).await;
        let response = post_decisions_with(port, &request_body("model-a"), &client_header).await;
        let answer: Value = response.json().await.unwrap();
        assert_eq!(answer["answers"]["auth"]["token"], expected);
    }
}

// ─── Paths ───

#[tokio::test]
async fn the_upstream_is_asked_for_an_uncompressed_response() {
    // The proxy parses the answer as JSON, so a client's `accept-encoding`
    // ends here instead of reaching the provider.
    let (upstream, port) = two_provider_proxy().await;
    let client_headers = [("accept-encoding", "gzip, br")];
    let response = post_decisions_with(port, &request_body("any"), &client_headers).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers().get("accept-encoding"), None);
    let received = upstream.received().await;
    assert_eq!(received[0].accept_encoding, None);
    assert_eq!(received[0].body["model"], "model-a");
}

#[tokio::test]
async fn origin_relative_provider_path_replaces_the_target_path() {
    let upstream = Upstream::default();
    let addr = spawn_upstream(upstream.clone()).await;
    // The target has a path, a query and a fragment of its own.
    let target = format!("http://{addr}/raw/openrouter/v1?tenant=1#fragment");
    let providers = vec![provider("alpha", "model-a", "/ok")];
    let port = spawn_proxy(target, None, decisions(TIMEOUT_SECS, providers)).await;

    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let received = upstream.received().await;
    assert_eq!(
        (received[0].path.as_str(), received[0].query.as_deref()),
        ("/ok", None)
    );
}

#[tokio::test]
async fn extra_request_fields_reach_the_upstream_and_only_the_model_is_replaced() {
    let (upstream, port) = two_provider_proxy().await;
    let mut body = request_body("any");
    body["assets"] = json!({"logo": "data:image/png;base64,AAAA"});
    body["provider"] = json!({"order": ["fast"]});
    post_decisions(port, &body).await;

    let mut expected = body.clone();
    expected["model"] = json!("model-a");
    assert_eq!(upstream.received().await[0].body, expected);
}

#[tokio::test]
async fn every_configured_path_serves_the_endpoint_and_get_is_405() {
    let upstream = Upstream::default();
    let addr = spawn_upstream(upstream.clone()).await;
    let mut config = decisions(TIMEOUT_SECS, vec![provider("alpha", "model-a", "/ok")]);
    config.paths = vec!["/decisions".to_string(), "/v1/decisions".to_string()];
    let port = spawn_proxy(target_base(addr), None, config).await;

    for path in ["/decisions", "/v1/decisions"] {
        let post = reqwest::Client::new()
            .post(url(port, path))
            .json(&request_body("any"))
            .send()
            .await
            .unwrap();
        assert_eq!(post.status(), StatusCode::OK, "POST {path}");
        let get = reqwest::Client::new()
            .get(url(port, path))
            .send()
            .await
            .unwrap();
        assert_eq!(get.status(), StatusCode::METHOD_NOT_ALLOWED, "GET {path}");
    }
    assert_eq!(upstream.paths().await, ["/ok", "/ok"]);
}

#[tokio::test]
async fn completions_still_go_through_the_catch_all() {
    let (upstream, port) = two_provider_proxy().await;
    let body = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "Hello"}]});

    let response = reqwest::Client::new()
        .post(url(port, "/v1/chat/completions"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_no_provider(&response);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"echo": "ok"})
    );

    let received = upstream.received().await;
    assert_eq!(received[0].path, "/raw/openrouter/v1/chat/completions");
    assert_eq!(
        received[0].body, body,
        "no decisions rewriting on this path"
    );
}
