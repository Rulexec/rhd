//! YAML configuration for the proxy.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use reqwest::Url;
use serde::Deserialize;

mod decisions;

pub use decisions::{DecisionProvider, Decisions};

/// Root configuration: `{ proxy: {...} }`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub proxy: Proxy,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Proxy {
    /// Port to listen on (bound to 127.0.0.1).
    pub port: u16,
    pub target: Target,
    /// Per-model overrides, keyed by the exact `model` string from the request body.
    #[serde(default)]
    pub models: HashMap<String, ModelConfig>,
    /// Optional upstream response timeout with transparent retry for
    /// completions requests.
    #[serde(default)]
    pub retry: Option<Retry>,
    /// Optional chat logging into a standalone SQLite database.
    #[serde(default)]
    pub logging: Option<Logging>,
    /// Optional cap on requests in flight to the upstream at once; further
    /// requests wait in a FIFO queue for a free slot.
    #[serde(default)]
    pub max_concurrent_requests: Option<u32>,
    /// Optional sliding-window limit on upstream requests.
    #[serde(default)]
    pub rate_limit: Option<RateLimit>,
    /// Optional Decisions endpoint (`POST` on each of its paths), served by a
    /// prioritized list of providers.
    #[serde(default)]
    pub decisions: Option<Decisions>,
}

/// Upstream rate limit (`proxy.rateLimit`): at most `requests` sends within any
/// sliding window of `perSeconds` seconds. Requests beyond it wait in a FIFO
/// queue instead of being proxied; an upstream `429` additionally pauses the
/// proxy for a growing cooldown before the request is retried.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RateLimit {
    /// Maximum requests sent upstream within one window.
    pub requests: u32,
    /// Window length in seconds.
    pub per_seconds: u64,
}

/// Upstream timeout & transparent retry configuration (`proxy.retry`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Retry {
    /// Abort the upstream request and retry when no response headers arrive
    /// within this many seconds. Applies to completions paths only.
    pub response_timeout_secs: u64,
    /// Total attempts per client request, including the original. `1` means
    /// a timeout ends the request with `504` and no retry.
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    /// Append a "Continue" user message to timeout-retry bodies, making each
    /// retry byte-distinct (suspected upstream stalls on identical resends).
    /// Transport-error retries always resend verbatim. Defaults to `true`;
    /// set `false` to restore byte-identical resends.
    #[serde(default = "default_continue_on_retry")]
    pub continue_on_retry: bool,
}

fn default_max_attempts() -> u32 {
    3
}

fn default_continue_on_retry() -> bool {
    true
}

/// Chat logging configuration (`proxy.logging`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Logging {
    /// Folder holding the logging SQLite database. Relative paths are resolved
    /// against the config file location by [`Config::load`].
    pub path: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Target {
    /// Absolute http(s) base URL to forward to, e.g. `https://example.org/raw/openrouter/v1`.
    pub path: String,
    /// Optional API key sent as `Authorization: Bearer <token>` on every forwarded request.
    ///
    /// Accepts either a raw string (used verbatim) or `{ env: "VAR_NAME" }` to resolve the
    /// token from an environment variable at startup.
    #[serde(default)]
    pub api_key: Option<ApiKey>,
}

/// Configurable API key: either a literal token or a reference to an environment variable.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ApiKey {
    /// Raw token string used verbatim.
    Literal(String),
    /// `{ env: "VAR_NAME" }` — the token is read from the named environment variable.
    FromEnv(EnvApiKey),
}

#[derive(Debug, Clone, Deserialize)]
pub struct EnvApiKey {
    pub env: String,
}

impl ApiKey {
    /// Resolves the API key into the literal token string.
    ///
    /// `Literal(s)` returns `s` directly; `FromEnv { env }` reads the variable from the
    /// process environment and fails with [`ConfigError::MissingEnvVar`] if unset.
    pub fn resolve(&self) -> Result<String, ConfigError> {
        match self {
            ApiKey::Literal(token) => Ok(token.clone()),
            ApiKey::FromEnv(source) => {
                std::env::var(&source.env).map_err(|_| ConfigError::MissingEnvVar {
                    env: source.env.clone(),
                })
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelConfig {
    /// Keys merged into the top level of the request body for this model.
    pub extra_body: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse config: {0}")]
    Parse(#[from] serde_yaml::Error),
    #[error("invalid target path {0:?}: expected an absolute http(s) URL")]
    InvalidTargetPath(String),
    #[error("invalid retry configuration: {detail}")]
    InvalidRetry { detail: String },
    #[error("invalid rateLimit configuration: {detail}")]
    InvalidRateLimit { detail: String },
    #[error("invalid maxConcurrentRequests: {detail}")]
    InvalidMaxConcurrentRequests { detail: String },
    #[error("invalid decisions configuration: {detail}")]
    InvalidDecisions { detail: String },
    #[error("environment variable {env:?} referenced by apiKey is not set")]
    MissingEnvVar { env: String },
    #[error("logging database error: {0}")]
    Logging(#[from] crate::logging::LoggingError),
}

impl Config {
    /// Parse and validate configuration from a YAML string.
    pub fn from_yaml(yaml: &str) -> Result<Self, ConfigError> {
        let config: Config = serde_yaml::from_str(yaml)?;
        config.proxy.target_url()?;
        if let Some(key) = &config.proxy.target.api_key {
            key.resolve()?;
        }
        if let Some(retry) = &config.proxy.retry {
            if retry.response_timeout_secs == 0 {
                return Err(ConfigError::InvalidRetry {
                    detail: "responseTimeoutSecs must be at least 1".to_string(),
                });
            }
            if retry.max_attempts == 0 {
                return Err(ConfigError::InvalidRetry {
                    detail: "maxAttempts must be at least 1".to_string(),
                });
            }
        }
        if let Some(rate_limit) = &config.proxy.rate_limit {
            if rate_limit.requests == 0 {
                return Err(ConfigError::InvalidRateLimit {
                    detail: "requests must be at least 1".to_string(),
                });
            }
            if rate_limit.per_seconds == 0 {
                return Err(ConfigError::InvalidRateLimit {
                    detail: "perSeconds must be at least 1".to_string(),
                });
            }
        }
        if config.proxy.max_concurrent_requests == Some(0) {
            return Err(ConfigError::InvalidMaxConcurrentRequests {
                detail: "maxConcurrentRequests must be at least 1".to_string(),
            });
        }
        if let Some(decisions) = &config.proxy.decisions {
            decisions.validate(&config.proxy.target_url()?)?;
        }
        Ok(config)
    }

    /// Read, parse, and validate configuration from a YAML file.
    ///
    /// A relative `proxy.logging.path` is rewritten in-place to an absolute path resolved
    /// against the config file's directory (so the same config file works from any cwd).
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let contents = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.display().to_string(),
            source,
        })?;
        let mut config = Self::from_yaml(&contents)?;
        config.resolve_logging_path(path)?;
        Ok(config)
    }

    /// Rewrites a relative `logging.path` to absolute, relative to the config file location.
    fn resolve_logging_path(&mut self, config_path: &Path) -> Result<(), ConfigError> {
        let Some(logging) = &mut self.proxy.logging else {
            return Ok(());
        };
        if logging.path.is_absolute() {
            return Ok(());
        }
        let base = match config_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => std::env::current_dir().map_err(|source| ConfigError::Io {
                path: config_path.display().to_string(),
                source,
            })?,
        };
        logging.path = base.join(&logging.path);
        Ok(())
    }
}

/// Parses an absolute http(s) URL with a host, the only form an upstream URL
/// may take (`target.path` and absolute `decisions.providers[].path` alike).
fn parse_absolute_http_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    let is_http = matches!(url.scheme(), "http" | "https") && url.host_str().is_some();
    is_http.then_some(url)
}

impl Proxy {
    /// Parsed and validated target base URL.
    pub fn target_url(&self) -> Result<Url, ConfigError> {
        parse_absolute_http_url(&self.target.path)
            .ok_or_else(|| ConfigError::InvalidTargetPath(self.target.path.clone()))
    }

    /// Resolved API key token, if configured. Reads the environment variable on every call
    /// when the key is `{ env: "..." }`; returns `MissingEnvVar` when the variable is unset.
    pub fn api_key(&self) -> Result<Option<String>, ConfigError> {
        self.target
            .api_key
            .as_ref()
            .map(|key| key.resolve())
            .transpose()
    }
}

#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod decisions_tests;
#[cfg(test)]
mod rate_limit_tests;
