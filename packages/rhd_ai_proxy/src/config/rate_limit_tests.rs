//! Unit tests for the `proxy.rateLimit` / `proxy.maxConcurrentRequests`
//! config sections.

use super::*;

const BASE: &str = r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
"#;

#[test]
fn parses_rate_limit_section() {
    let config = Config::from_yaml(&format!(
        "{BASE}  rateLimit:\n    requests: 20\n    perSeconds: 10\n"
    ))
    .unwrap();
    let rate_limit = config.proxy.rate_limit.expect("rateLimit should parse");
    assert_eq!(rate_limit.requests, 20);
    assert_eq!(rate_limit.per_seconds, 10);
}

#[test]
fn rate_limit_defaults_to_none() {
    let config = Config::from_yaml(BASE).unwrap();
    assert!(config.proxy.rate_limit.is_none());
}

#[test]
fn rejects_unknown_rate_limit_field() {
    let err = Config::from_yaml(&format!(
        "{BASE}  rateLimit:\n    requests: 10\n    perSeconds: 1\n    extra: true\n"
    ))
    .unwrap_err();
    assert!(matches!(err, ConfigError::Parse(_)));
}

#[test]
fn rejects_snake_case_rate_limit_fields() {
    let err = Config::from_yaml(&format!(
        "{BASE}  rateLimit:\n    requests: 10\n    per_seconds: 1\n"
    ))
    .unwrap_err();
    assert!(matches!(err, ConfigError::Parse(_)));
}

#[test]
fn rejects_missing_rate_limit_window() {
    let err = Config::from_yaml(&format!("{BASE}  rateLimit:\n    requests: 10\n")).unwrap_err();
    assert!(matches!(err, ConfigError::Parse(_)));
}

#[test]
fn rejects_zero_rate_limit_requests() {
    let err = Config::from_yaml(&format!(
        "{BASE}  rateLimit:\n    requests: 0\n    perSeconds: 1\n"
    ))
    .unwrap_err();
    assert!(matches!(err, ConfigError::InvalidRateLimit { .. }));
}

#[test]
fn rejects_zero_rate_limit_window() {
    let err = Config::from_yaml(&format!(
        "{BASE}  rateLimit:\n    requests: 10\n    perSeconds: 0\n"
    ))
    .unwrap_err();
    assert!(matches!(err, ConfigError::InvalidRateLimit { .. }));
}

#[test]
fn parses_max_concurrent_requests() {
    let config = Config::from_yaml(&format!("{BASE}  maxConcurrentRequests: 5\n")).unwrap();
    assert_eq!(config.proxy.max_concurrent_requests, Some(5));
}

#[test]
fn max_concurrent_requests_defaults_to_none() {
    let config = Config::from_yaml(BASE).unwrap();
    assert_eq!(config.proxy.max_concurrent_requests, None);
}

#[test]
fn rejects_zero_max_concurrent_requests() {
    let err = Config::from_yaml(&format!("{BASE}  maxConcurrentRequests: 0\n")).unwrap_err();
    assert!(matches!(
        err,
        ConfigError::InvalidMaxConcurrentRequests { .. }
    ));
}

#[test]
fn limits_combine_with_each_other_and_with_retry() {
    let config = Config::from_yaml(&format!(
        "{}  maxConcurrentRequests: 3\n  rateLimit:\n    requests: 10\n    perSeconds: 1\n  retry:\n    responseTimeoutSecs: 60\n",
        BASE
    ))
    .unwrap();
    assert_eq!(config.proxy.max_concurrent_requests, Some(3));
    assert_eq!(config.proxy.rate_limit.unwrap().requests, 10);
    assert!(config.proxy.retry.is_some());
}
