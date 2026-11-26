//! Unit tests for [`crate::config`] — extracted from config.rs to keep source
//! files under the 500-line limit.

    use super::*;

    const EXAMPLE: &str = r#"
proxy:
  port: 1234
  target:
    path: https://example.org/raw/openrouter/v1
  models:
    "z-ai/glm-5.3":
      extraBody:
        provider:
          sort: throughput
          max_price: {"prompt": 1, "completion": 2}
"#;

    #[test]
    fn parses_example_config() {
        let config = Config::from_yaml(EXAMPLE).unwrap();
        assert_eq!(config.proxy.port, 1234);
        assert_eq!(
            config.proxy.target.path,
            "https://example.org/raw/openrouter/v1"
        );
        assert!(config.proxy.target.api_key.is_none());
        let model = config.proxy.models.get("z-ai/glm-5.3").unwrap();
        assert_eq!(model.extra_body["provider"]["sort"], "throughput");
        assert_eq!(model.extra_body["provider"]["max_price"]["prompt"], 1);
        assert_eq!(model.extra_body["provider"]["max_price"]["completion"], 2);
    }

    #[test]
    fn models_section_is_optional() {
        let config = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
"#,
        )
        .unwrap();
        assert!(config.proxy.models.is_empty());
    }

    #[test]
    fn rejects_unknown_top_level_field() {
        let err = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
extra: true
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::Parse(_)));
    }

    #[test]
    fn rejects_snake_case_extra_body() {
        let err = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
  models:
    "a":
      extra_body: {}
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::Parse(_)));
    }

    #[test]
    fn rejects_non_absolute_target_path() {
        let err = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: /relative/path
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::InvalidTargetPath(_)));
    }

    #[test]
    fn rejects_non_http_target_scheme() {
        let err = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: ftp://example.com/v1
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::InvalidTargetPath(_)));
    }

    #[test]
    fn load_reports_missing_file() {
        let err = Config::load("/nonexistent/rhd_ai_proxy_config.yaml").unwrap_err();
        assert!(matches!(err, ConfigError::Io { .. }));
    }

    #[test]
    fn parses_literal_api_key() {
        let config = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
    apiKey: sk-literal-1234
"#,
        )
        .unwrap();
        assert_eq!(config.proxy.api_key().unwrap().as_deref(), Some("sk-literal-1234"));
    }

    #[test]
    fn parses_env_api_key_when_var_is_set() {
        std::env::set_var("RHD_AI_PROXY_TEST_KEY", "sk-from-env-5678");
        let config = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
    apiKey: { env: RHD_AI_PROXY_TEST_KEY }
"#,
        )
        .unwrap();
        assert_eq!(config.proxy.api_key().unwrap().as_deref(), Some("sk-from-env-5678"));
        std::env::remove_var("RHD_AI_PROXY_TEST_KEY");
    }

    #[test]
    fn rejects_env_api_key_when_var_is_unset() {
        std::env::remove_var("RHD_AI_PROXY_DEFINITELY_UNSET");
        let err = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
    apiKey: { env: RHD_AI_PROXY_DEFINITELY_UNSET }
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::MissingEnvVar { .. }));
    }

    #[test]
    fn api_key_defaults_to_none_when_omitted() {
        let config = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
"#,
        )
        .unwrap();
        assert!(config.proxy.api_key().unwrap().is_none());
    }

    #[test]
    fn parses_retry_section() {
        let config = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
  retry:
    responseTimeoutSecs: 120
    maxAttempts: 5
"#,
        )
        .unwrap();
        let retry = config.proxy.retry.expect("retry should parse");
        assert_eq!(retry.response_timeout_secs, 120);
        assert_eq!(retry.max_attempts, 5);
    }

    #[test]
    fn retry_max_attempts_defaults_to_three() {
        let config = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
  retry:
    responseTimeoutSecs: 60
"#,
        )
        .unwrap();
        let retry = config.proxy.retry.expect("retry should parse");
        assert_eq!(retry.response_timeout_secs, 60);
        assert_eq!(retry.max_attempts, 3);
    }

    #[test]
    fn retry_continue_on_retry_defaults_to_true() {
        let config = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
  retry:
    responseTimeoutSecs: 60
"#,
        )
        .unwrap();
        let retry = config.proxy.retry.expect("retry should parse");
        assert!(retry.continue_on_retry);
    }

    #[test]
    fn retry_continue_on_retry_can_be_disabled() {
        let config = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
  retry:
    responseTimeoutSecs: 60
    continueOnRetry: false
"#,
        )
        .unwrap();
        let retry = config.proxy.retry.expect("retry should parse");
        assert!(!retry.continue_on_retry);
    }

    #[test]
    fn retry_defaults_to_none() {
        let config = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
"#,
        )
        .unwrap();
        assert!(config.proxy.retry.is_none());
    }

    #[test]
    fn rejects_unknown_retry_field() {
        let err = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
  retry:
    responseTimeoutSecs: 60
    extra: true
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::Parse(_)));
    }

    #[test]
    fn rejects_zero_retry_timeout() {
        let err = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
  retry:
    responseTimeoutSecs: 0
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::InvalidRetry { .. }));
    }

    #[test]
    fn rejects_zero_retry_attempts() {
        let err = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
  retry:
    responseTimeoutSecs: 60
    maxAttempts: 0
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::InvalidRetry { .. }));
    }

    #[test]
    fn parses_logging_section() {
        let config = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
  logging:
    path: ./proxy-logs
"#,
        )
        .unwrap();
        let logging = config.proxy.logging.expect("logging should parse");
        assert_eq!(logging.path, PathBuf::from("./proxy-logs"));
    }

    #[test]
    fn logging_defaults_to_none() {
        let config = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
"#,
        )
        .unwrap();
        assert!(config.proxy.logging.is_none());
    }

    #[test]
    fn rejects_unknown_logging_field() {
        let err = Config::from_yaml(
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
  logging:
    path: ./logs
    extra: true
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::Parse(_)));
    }

    fn write_temp_config(name: &str, contents: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "rhd_ai_proxy_config_test_{name}_{}.yaml",
            std::process::id()
        ));
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn load_resolves_relative_logging_path_against_config_file() {
        let config_path = write_temp_config(
            "relative",
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
  logging:
    path: ./proxy-logs
"#,
        );
        let config = Config::load(&config_path).unwrap();
        let logging = config.proxy.logging.expect("logging should parse");
        assert_eq!(
            logging.path,
            config_path.parent().unwrap().join("proxy-logs")
        );
        let _ = std::fs::remove_file(&config_path);
    }

    #[test]
    fn load_keeps_absolute_logging_path() {
        let config_path = write_temp_config(
            "absolute",
            r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/v1
  logging:
    path: /var/log/ai-proxy
"#,
        );
        let config = Config::load(&config_path).unwrap();
        let logging = config.proxy.logging.expect("logging should parse");
        assert_eq!(logging.path, PathBuf::from("/var/log/ai-proxy"));
        let _ = std::fs::remove_file(&config_path);
    }
