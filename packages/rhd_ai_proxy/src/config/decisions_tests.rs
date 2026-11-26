//! Unit tests for the `proxy.decisions` config section.

use super::*;

const BASE: &str = r#"
proxy:
  port: 1
  target:
    path: http://localhost:9000/raw/v1
"#;

const ONE_PROVIDER: &str = "    providers:
      - name: alpha
        model: model-a
        path: /decisions/a
";

/// A config with the given `decisions` section, indented under `proxy:`.
fn config_with(section: &str) -> Result<Config, ConfigError> {
    Config::from_yaml(&format!("{BASE}  decisions:\n{section}"))
}

/// The detail of the `InvalidDecisions` error the section is rejected with.
fn rejection(section: &str) -> String {
    match config_with(section).unwrap_err() {
        ConfigError::InvalidDecisions { detail } => detail,
        err => panic!("expected InvalidDecisions, got: {err}"),
    }
}

#[test]
fn section_is_none_when_omitted() {
    assert!(Config::from_yaml(BASE).unwrap().proxy.decisions.is_none());
}

#[test]
fn defaults_when_omitted() {
    let config = config_with(ONE_PROVIDER).unwrap();
    let decisions = config.proxy.decisions.expect("decisions should parse");
    assert_eq!(decisions.paths, ["/decisions"]);
    assert_eq!(decisions.any_model, "any");
    assert_eq!(decisions.response_timeout_secs, 10);
    let provider = &decisions.providers[0];
    assert!(provider.api_key.is_none());
    assert_eq!(provider.unwrap, None);
}

#[test]
fn parses_every_field() {
    let config = config_with(
        "    paths: [/decisions, /v1/decisions]
    anyModel: auto
    responseTimeoutSecs: 3
    providers:
      - name: alpha
        model: model-a
        path: /decisions/a
        apiKey: sk-literal
        unwrap: response
",
    )
    .unwrap();
    let decisions = config.proxy.decisions.expect("decisions should parse");
    assert_eq!(decisions.paths, ["/decisions", "/v1/decisions"]);
    assert_eq!(decisions.any_model, "auto");
    assert_eq!(decisions.response_timeout_secs, 3);
    let provider = &decisions.providers[0];
    assert_eq!(provider.name, "alpha");
    assert_eq!(provider.model, "model-a");
    assert_eq!(provider.unwrap.as_deref(), Some("response"));
    assert_eq!(
        provider.resolve_api_key().unwrap().as_deref(),
        Some("sk-literal")
    );
}

#[test]
fn rejects_unknown_decisions_field() {
    assert!(matches!(
        config_with(&format!("{ONE_PROVIDER}    extra: true\n")).unwrap_err(),
        ConfigError::Parse(_)
    ));
}

#[test]
fn rejects_unknown_provider_field() {
    let section = "    providers:
      - name: alpha
        model: model-a
        path: /decisions/a
        extra: true
";
    assert!(matches!(
        config_with(section).unwrap_err(),
        ConfigError::Parse(_)
    ));
}

#[test]
fn rejects_empty_providers() {
    assert_eq!(
        rejection("    providers: []\n"),
        "providers must list at least one provider"
    );
}

#[test]
fn rejects_empty_paths() {
    let section = format!("    paths: []\n{ONE_PROVIDER}");
    assert_eq!(rejection(&section), "paths must list at least one path");
}

#[test]
fn rejects_path_without_leading_slash() {
    let section = format!("    paths: [decisions]\n{ONE_PROVIDER}");
    assert_eq!(
        rejection(&section),
        "paths entry \"decisions\" must start with '/'"
    );
}

#[test]
fn rejects_path_that_shadows_the_completions_proxy() {
    for path in ["/chat/completions", "/v1/completions"] {
        let section = format!("    paths: [{path}]\n{ONE_PROVIDER}");
        assert_eq!(
            rejection(&section),
            format!("paths entry {path:?} would shadow the completions proxy")
        );
    }
}

#[test]
fn rejects_duplicate_paths() {
    let section = format!("    paths: [/decisions, /decisions]\n{ONE_PROVIDER}");
    assert_eq!(rejection(&section), "duplicate paths entry \"/decisions\"");
}

#[test]
fn rejects_zero_timeout() {
    let section = format!("    responseTimeoutSecs: 0\n{ONE_PROVIDER}");
    assert_eq!(
        rejection(&section),
        "responseTimeoutSecs must be at least 1"
    );
}

#[test]
fn rejects_empty_any_model() {
    let section = format!("    anyModel: \"\"\n{ONE_PROVIDER}");
    assert_eq!(rejection(&section), "anyModel must not be empty");
}

#[test]
fn rejects_duplicate_provider_names() {
    let section = format!(
        "{ONE_PROVIDER}      - name: alpha
        model: model-b
        path: /decisions/b
"
    );
    assert_eq!(rejection(&section), "duplicate provider name \"alpha\"");
}

#[test]
fn rejects_duplicate_provider_models() {
    let section = format!(
        "{ONE_PROVIDER}      - name: beta
        model: model-a
        path: /decisions/b
"
    );
    assert_eq!(rejection(&section), "duplicate provider model \"model-a\"");
}

#[test]
fn rejects_any_model_listed_as_provider_model() {
    let section = format!("    anyModel: model-a\n{ONE_PROVIDER}");
    assert_eq!(
        rejection(&section),
        "anyModel \"model-a\" must not be listed as a provider model"
    );
}

#[test]
fn rejects_provider_path_that_is_no_url() {
    for path in ["decisions/a", "ftp://example.org/a", "http://"] {
        let section = format!(
            "    providers:\n      - name: alpha\n        model: model-a\n        path: {path}\n"
        );
        assert_eq!(
            rejection(&section),
            format!("provider \"alpha\": path {path:?} is not an absolute http(s) URL")
        );
    }
}

#[test]
fn rejects_provider_key_with_unset_env_var() {
    std::env::remove_var("RHD_AI_PROXY_DECISIONS_UNSET");
    let section = format!(
        "{ONE_PROVIDER}        apiKey: {{ env: RHD_AI_PROXY_DECISIONS_UNSET }}
"
    );
    assert_eq!(
        rejection(&section),
        "provider \"alpha\": environment variable \"RHD_AI_PROXY_DECISIONS_UNSET\" \
         referenced by apiKey is not set"
    );
}

#[test]
fn origin_relative_path_replaces_the_target_path_and_drops_its_query() {
    let config = Config::from_yaml(&format!(
        "{BASE}  decisions:\n    paths: [/decisions]\n{ONE_PROVIDER}"
    ))
    .unwrap();
    let target = Url::parse("http://localhost:9000/raw/v1?tenant=1#fragment").unwrap();
    let provider = &config.proxy.decisions.unwrap().providers[0];
    assert_eq!(
        provider.resolve_url(&target).unwrap().as_str(),
        "http://localhost:9000/decisions/a"
    );
}

#[test]
fn absolute_provider_path_is_kept_as_is() {
    let config = config_with(
        "    providers:
      - name: alpha
        model: model-a
        path: https://decisions.example.org/api/v1/decisions?version=1
",
    )
    .unwrap();
    let target = Url::parse("http://localhost:9000/raw/v1").unwrap();
    let provider = &config.proxy.decisions.unwrap().providers[0];
    assert_eq!(
        provider.resolve_url(&target).unwrap().as_str(),
        "https://decisions.example.org/api/v1/decisions?version=1"
    );
}

#[test]
fn provider_key_resolves_from_env_when_var_is_set() {
    std::env::set_var("RHD_AI_PROXY_DECISIONS_SET", "sk-from-env");
    let section = format!(
        "{ONE_PROVIDER}        apiKey: {{ env: RHD_AI_PROXY_DECISIONS_SET }}
"
    );
    let config = config_with(&section).unwrap();
    let provider = &config.proxy.decisions.unwrap().providers[0];
    assert_eq!(
        provider.resolve_api_key().unwrap().as_deref(),
        Some("sk-from-env")
    );
    std::env::remove_var("RHD_AI_PROXY_DECISIONS_SET");
}
