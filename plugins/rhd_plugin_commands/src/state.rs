//! `commands:1` plugin-state payload and push for the commands plugin.
//!
//! Mirrors `rhd_plugin_mcp`'s `status.rs` minus the tracker: the registry is
//! loaded once at startup and never changes at runtime, so the payload is
//! built straight from the [`CommandRegistry`] and pushed exactly once, right
//! after registration. The server keeps the state readable while the plugin
//! is down ("last known"), so no refresh loop is needed.

use rhd_chat_api::{StateFormat, UpdatePluginStateParams};
use rhd_chat_client::ChatClient;
use serde::Serialize;

use crate::config::{CommandRegistry, ResolvedStep};

/// The state key and schema this plugin publishes.
pub const STATE_KEY: &str = "commands";
pub const STATE_SCHEMA: &str = "commands:1";

/// One step of a command, as published in the `commands:1` payload.
///
/// Prompt steps never include the file content — the payload describes
/// commands (for autocomplete), it does not carry data.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum CommandStateStep {
    ChatTags {
        add: Vec<String>,
        remove: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    MessageTags {
        add: Vec<String>,
        remove: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    Prompt {
        role: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
}

impl From<&ResolvedStep> for CommandStateStep {
    fn from(step: &ResolvedStep) -> Self {
        match step {
            ResolvedStep::ChatTags {
                add,
                remove,
                description,
            } => CommandStateStep::ChatTags {
                add: add.clone(),
                remove: remove.clone(),
                description: description.clone(),
            },
            ResolvedStep::MessageTags {
                add,
                remove,
                description,
            } => CommandStateStep::MessageTags {
                add: add.clone(),
                remove: remove.clone(),
                description: description.clone(),
            },
            // `name` and `content` are dropped on purpose: the entry already
            // carries the command name, and prompt file content never leaves
            // the plugin.
            ResolvedStep::Prompt {
                role,
                description,
                ..
            } => CommandStateStep::Prompt {
                role: role.clone(),
                description: description.clone(),
            },
        }
    }
}

/// One entry of the `commands:1` payload.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CommandStateEntry {
    pub name: String,
    /// First non-empty step description; omitted when no step carries one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub steps: Vec<CommandStateStep>,
}

/// The full `commands:1` state content.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct CommandStatePayload {
    pub commands: Vec<CommandStateEntry>,
}

/// Command-level description: the first non-empty step description, if any.
fn command_description(steps: &[ResolvedStep]) -> Option<String> {
    steps
        .iter()
        .filter_map(|step| match step {
            ResolvedStep::ChatTags { description, .. }
            | ResolvedStep::MessageTags { description, .. }
            | ResolvedStep::Prompt { description, .. } => description.as_deref(),
        })
        .find(|description| !description.is_empty())
        .map(|description| description.to_string())
}

/// Serialize the registry into the `commands:1` payload.
///
/// Entries are sorted by name: the YAML `commands:` map is a `HashMap` (so
/// config order is already lost), and sorted output keeps the payload stable
/// and dedup friendly for merging consumers.
pub fn payload_json(registry: &CommandRegistry) -> String {
    let mut entries: Vec<CommandStateEntry> = registry
        .entries()
        .map(|(name, steps)| CommandStateEntry {
            name: name.to_string(),
            description: command_description(steps),
            steps: steps.iter().map(CommandStateStep::from).collect(),
        })
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    serde_json::to_string(&CommandStatePayload { commands: entries }).unwrap()
}

/// Push the `commands:1` state once (config is static — no runtime updates).
pub async fn push_state(client: &ChatClient, registry: &CommandRegistry) -> Result<(), StateError> {
    client
        .update_plugin_state(UpdatePluginStateParams {
            key: STATE_KEY.to_string(),
            content: payload_json(registry),
            format: StateFormat::Json,
            schema: STATE_SCHEMA.to_string(),
        })
        .await
        .map_err(|e| StateError::Push(e.to_string()))?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("failed to push commands state: {0}")]
    Push(String),
}

#[cfg(test)]
mod tests;
