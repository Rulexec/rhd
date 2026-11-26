//! Unit tests for [`crate::proxy`] — extracted from the proxy module to keep
//! source files under the line limit.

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
    assert_eq!(
        built.as_str(),
        "http://127.0.0.1:9000/v1/chat/completions?foo=bar"
    );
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

#[test]
fn timeout_retry_budget_ignores_429_resends() {
    use super::upstream::retry_allowed;
    // maxAttempts = 1: a 429 resend must not consume the only timeout-bound send.
    assert!(!retry_allowed(1, 0, 1));
    assert!(!retry_allowed(2, 1, 1));
    // maxAttempts = 3: three timeout-bound sends are allowed, however many 429
    // resends happened in between (attempt 5 is the third such send).
    assert!(retry_allowed(1, 0, 3));
    assert!(retry_allowed(2, 1, 3));
    assert!(retry_allowed(3, 2, 3));
    assert!(retry_allowed(4, 2, 3));
    assert!(!retry_allowed(5, 2, 3));
}
