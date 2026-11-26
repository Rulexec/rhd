//! The `proxy.decisions` section: routes, providers, upstream URL resolution
//! and startup validation of the Decisions endpoint.

use std::collections::HashSet;

use reqwest::Url;
use serde::Deserialize;

use super::{parse_absolute_http_url, ApiKey, ConfigError};
use crate::transform::is_completions_path;

/// Decisions endpoint configuration (`proxy.decisions`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Decisions {
    /// Client-facing routes of the `POST` endpoint, each starting with `/`.
    #[serde(default = "default_decisions_paths")]
    pub paths: Vec<String>,
    /// Model alias that tries every provider in list order.
    #[serde(default = "default_any_model")]
    pub any_model: String,
    /// Seconds to wait for a provider's response, per attempt.
    #[serde(default = "default_decisions_timeout")]
    pub response_timeout_secs: u64,
    /// Providers in priority order; the first valid answer wins.
    pub providers: Vec<DecisionProvider>,
}

/// One Decisions provider (`proxy.decisions.providers[]`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecisionProvider {
    /// Reported in the provider header and the logs; unique.
    pub name: String,
    /// Accepted in the request's `model` and written into the upstream body; unique.
    pub model: String,
    /// `/...` replaces the path of the `target.path` URL (same origin, query
    /// dropped); an absolute http(s) URL is used as is.
    pub path: String,
    /// Overrides `target.apiKey` for this provider.
    #[serde(default)]
    pub api_key: Option<ApiKey>,
    /// Body key holding the real payload, for providers that wrap it.
    #[serde(default)]
    pub unwrap: Option<String>,
}

fn default_decisions_paths() -> Vec<String> {
    vec!["/decisions".to_string()]
}

fn default_any_model() -> String {
    "any".to_string()
}

fn default_decisions_timeout() -> u64 {
    10
}

/// The first value that was already seen.
fn first_duplicate<'a>(values: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut seen = HashSet::new();
    values.into_iter().find(|value| !seen.insert(*value))
}

fn invalid(detail: impl Into<String>) -> ConfigError {
    ConfigError::InvalidDecisions {
        detail: detail.into(),
    }
}

impl DecisionProvider {
    /// Upstream URL of this provider.
    ///
    /// A path starting with `/` keeps the origin of `target` (scheme, host,
    /// port) and replaces everything else. Any other value must be an absolute
    /// http(s) URL, like `target.path` itself.
    pub fn resolve_url(&self, target: &Url) -> Result<Url, ConfigError> {
        if self.path.starts_with('/') {
            let mut url = target.clone();
            url.set_path(&self.path);
            url.set_query(None);
            url.set_fragment(None);
            return Ok(url);
        }
        parse_absolute_http_url(&self.path).ok_or_else(|| {
            self.context(format_args!(
                "path {:?} is not an absolute http(s) URL",
                self.path
            ))
        })
    }

    /// This provider's own API key. `Ok(None)` when it has none and inherits
    /// `target.apiKey`.
    pub fn resolve_api_key(&self) -> Result<Option<String>, ConfigError> {
        self.api_key
            .as_ref()
            .map(ApiKey::resolve)
            .transpose()
            .map_err(|err| self.context(err))
    }

    /// An `InvalidDecisions` error naming this provider.
    fn context(&self, err: impl std::fmt::Display) -> ConfigError {
        ConfigError::InvalidDecisions {
            detail: format!("provider {:?}: {err}", self.name),
        }
    }
}

impl Decisions {
    /// Startup validation, called at the end of [`super::Config::from_yaml`].
    pub(super) fn validate(&self, target: &Url) -> Result<(), ConfigError> {
        if self.providers.is_empty() {
            return Err(invalid("providers must list at least one provider"));
        }
        if self.paths.is_empty() {
            return Err(invalid("paths must list at least one path"));
        }
        if let Some(path) = self.paths.iter().find(|path| !path.starts_with('/')) {
            return Err(invalid(format!("paths entry {path:?} must start with '/'")));
        }
        // Such a route would take the completions traffic off the catch-all.
        if let Some(path) = self.paths.iter().find(|path| is_completions_path(path)) {
            return Err(invalid(format!(
                "paths entry {path:?} would shadow the completions proxy"
            )));
        }
        // Registering one route twice makes the router panic at startup.
        let paths = self.paths.iter().map(String::as_str);
        if let Some(path) = first_duplicate(paths) {
            return Err(invalid(format!("duplicate paths entry {path:?}")));
        }
        if self.response_timeout_secs == 0 {
            return Err(invalid("responseTimeoutSecs must be at least 1"));
        }
        if self.any_model.is_empty() {
            return Err(invalid("anyModel must not be empty"));
        }
        let providers = &self.providers;
        let names = providers.iter().map(|provider| provider.name.as_str());
        if let Some(name) = first_duplicate(names) {
            return Err(invalid(format!("duplicate provider name {name:?}")));
        }
        let models = providers.iter().map(|provider| provider.model.as_str());
        if let Some(model) = first_duplicate(models) {
            return Err(invalid(format!("duplicate provider model {model:?}")));
        }
        if providers
            .iter()
            .any(|provider| provider.model == self.any_model)
        {
            return Err(invalid(format!(
                "anyModel {:?} must not be listed as a provider model",
                self.any_model
            )));
        }
        for provider in providers {
            provider.resolve_url(target)?;
            provider.resolve_api_key()?;
        }
        Ok(())
    }
}
