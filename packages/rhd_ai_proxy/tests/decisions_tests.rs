//! End-to-end tests for the Decisions endpoint: how the request's `model`
//! selects the provider chain, and how the chain fails over
//! (see plans/proxy-decisions-endpoint.md).

mod decisions_support;

use axum::http::StatusCode;
use serde_json::{json, Value};

use decisions_support::*;

/// Timeout of every attempt: short, so the hang tests stay fast.
const TIMEOUT_SECS: u64 = 1;

/// Proxy whose providers are `first` and `second`, in that order, in front
/// of the scripted upstream.
async fn proxy_with(first: DecisionProvider, second: DecisionProvider) -> (Upstream, u16) {
    let upstream = Upstream::default();
    let addr = spawn_upstream(upstream.clone()).await;
    let config = decisions(TIMEOUT_SECS, vec![first, second]);
    let port = spawn_proxy(target_base(addr), None, config).await;
    (upstream, port)
}

/// Proxy whose first provider is `first` and whose second provider, `beta`,
/// answers on `/ok`.
async fn proxy_with_first(first: DecisionProvider) -> (Upstream, u16) {
    proxy_with(first, provider("beta", "model-b", "/ok")).await
}

/// `any` moves past the first provider, whatever went wrong there, and
/// returns beta's answer on the second attempt.
async fn assert_falls_back(first: DecisionProvider, first_path: &str) {
    let (upstream, port) = proxy_with_first(first).await;
    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_provider(&response, "beta");
    assert_attempts(&response, 2);
    let answer: Value = response.json().await.unwrap();
    assert_eq!(answer["provider"], "upstream-provider");
    assert_eq!(upstream.paths().await, [first_path, "/ok"]);
}

// ─── Routing and fallback with `any` ───

#[tokio::test]
async fn any_takes_the_first_valid_answer_and_rewrites_only_the_model() {
    let (upstream, port) = proxy_with_first(provider("alpha", "model-a", "/ok")).await;

    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_provider(&response, "alpha");
    assert_attempts(&response, 1);
    // The upstream's own `id` and `provider` are kept; `/ok` echoes `model`.
    let answer: Value = response.json().await.unwrap();
    assert_eq!(answer["id"], "upstream-id");
    assert_eq!(answer["provider"], "upstream-provider");
    assert_eq!(answer["model"], "model-a");

    let received = upstream.received().await;
    assert_eq!(
        received.len(),
        1,
        "the first provider answered: no fallback"
    );
    assert_eq!(
        received[0].body["model"], "model-a",
        "the upstream never sees `any`"
    );
}

#[tokio::test]
async fn any_falls_back_on_503() {
    assert_falls_back(provider("alpha", "model-a", "/fail503"), "/fail503").await;
}

#[tokio::test]
async fn any_falls_back_on_400() {
    // A capability gap of the first provider arrives as a 400.
    assert_falls_back(provider("alpha", "model-a", "/fail400"), "/fail400").await;
}

#[tokio::test]
async fn any_falls_back_on_429_without_rate_limit() {
    assert_falls_back(provider("alpha", "model-a", "/fail429"), "/fail429").await;
}

#[tokio::test]
async fn any_falls_back_on_2xx_without_answers() {
    assert_falls_back(provider("alpha", "model-a", "/invalid"), "/invalid").await;
}

#[tokio::test]
async fn any_falls_back_when_the_first_provider_hangs() {
    assert_falls_back(provider("alpha", "model-a", "/hang"), "/hang").await;
}

#[tokio::test]
async fn any_falls_back_when_the_first_provider_is_unreachable() {
    let dead = unreachable_url().await;
    let (upstream, port) = proxy_with_first(provider("alpha", "model-a", &dead)).await;

    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_provider(&response, "beta");
    assert_attempts(&response, 2);
    assert_eq!(upstream.paths().await, ["/ok"]);
}

// ─── Chain exhausted with `any` ───

#[tokio::test]
async fn any_answers_with_the_last_4xx_when_every_provider_fails() {
    // 503 from alpha, then 400 from beta: the 400 is the telling answer.
    let (upstream, port) = proxy_with(
        provider("alpha", "model-a", "/fail503"),
        provider("beta", "model-b", "/fail400"),
    )
    .await;

    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_no_provider(&response);
    assert_attempts(&response, 2);
    let error: Value = response.json().await.unwrap();
    assert_eq!(
        error,
        json!({"error": {"code": 400, "message": "Bad Request", "upstream": {"detail": "bad question"}}})
    );
    assert_eq!(upstream.paths().await, ["/fail503", "/fail400"]);
}

#[tokio::test]
async fn any_prefers_a_4xx_over_a_later_5xx() {
    // 400 from alpha, then 503 from beta: the remembered 400 still answers.
    let (upstream, port) = proxy_with(
        provider("alpha", "model-a", "/fail400"),
        provider("beta", "model-b", "/fail503"),
    )
    .await;

    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_attempts(&response, 2);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["error"]["upstream"]["detail"], "bad question");
    assert_eq!(upstream.paths().await, ["/fail400", "/fail503"]);
}

#[tokio::test]
async fn any_keeps_the_last_5xx_when_no_provider_answers() {
    let (upstream, port) = proxy_with(
        provider("alpha", "model-a", "/fail503"),
        provider("beta", "model-b", "/fail503"),
    )
    .await;

    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_attempts(&response, 2);
    // An upstream body that already has an `error` key passes unchanged.
    let error: Value = response.json().await.unwrap();
    assert_eq!(
        error,
        json!({"error": {"code": 503, "message": "upstream unavailable"}})
    );
    assert_eq!(upstream.paths().await, ["/fail503", "/fail503"]);
}

#[tokio::test]
async fn any_returns_504_when_every_provider_times_out() {
    let (upstream, port) = proxy_with(
        provider("alpha", "model-a", "/hang"),
        provider("beta", "model-b", "/hang"),
    )
    .await;

    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_no_provider(&response);
    assert_attempts(&response, 2);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["error"]["code"], 504);
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("within 1s (2 tried)"), "{message}");
    assert_eq!(upstream.paths().await, ["/hang", "/hang"]);
}

#[tokio::test]
async fn any_returns_502_when_every_provider_is_unreachable() {
    let dead = unreachable_url().await;
    let (upstream, port) = proxy_with(
        provider("alpha", "model-a", &dead),
        provider("beta", "model-b", &dead),
    )
    .await;

    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_no_provider(&response);
    assert_attempts(&response, 2);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["error"]["code"], 502);
    assert!(upstream.received().await.is_empty());
}

// ─── Specific model ───

#[tokio::test]
async fn specific_model_uses_only_its_provider_whatever_its_position() {
    let upstream = Upstream::default();
    let addr = spawn_upstream(upstream.clone()).await;
    let alpha = provider("alpha", "model-a", "/fail503");
    let beta = provider("beta", "model-b", "/ok");
    for providers in [
        vec![alpha.clone(), beta.clone()],
        vec![beta.clone(), alpha.clone()],
    ] {
        let port = spawn_proxy(target_base(addr), None, decisions(TIMEOUT_SECS, providers)).await;
        let response = post_decisions(port, &request_body("model-b")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_provider(&response, "beta");
        assert_attempts(&response, 1);
        let answer: Value = response.json().await.unwrap();
        assert_eq!(answer["model"], "model-b");
    }
    assert_eq!(
        upstream.paths().await,
        ["/ok", "/ok"],
        "only beta is ever called"
    );
}

#[tokio::test]
async fn specific_model_returns_the_upstream_503_without_fallback() {
    let (upstream, port) = proxy_with(
        provider("alpha", "model-a", "/ok"),
        provider("beta", "model-b", "/fail503"),
    )
    .await;

    let response = post_decisions(port, &request_body("model-b")).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_no_provider(&response);
    assert_attempts(&response, 1);
    let error: Value = response.json().await.unwrap();
    assert_eq!(
        error,
        json!({"error": {"code": 503, "message": "upstream unavailable"}}),
        "the upstream error body is passed through"
    );
    assert_eq!(
        upstream.paths().await,
        ["/fail503"],
        "the other provider is not called"
    );
}

#[tokio::test]
async fn specific_model_times_out_with_504_without_fallback() {
    let (upstream, port) = proxy_with(
        provider("alpha", "model-a", "/ok"),
        provider("beta", "model-b", "/hang"),
    )
    .await;

    let response = post_decisions(port, &request_body("model-b")).await;
    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_attempts(&response, 1);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["error"]["code"], 504);
    assert_eq!(upstream.paths().await, ["/hang"]);
}
