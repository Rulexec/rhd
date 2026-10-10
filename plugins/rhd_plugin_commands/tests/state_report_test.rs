//! Integration: `run_plugin` publishes the static `commands:1` state right
//! after registration — asserted through the live subscription pipeline and
//! cross-checked via `getPluginStates` persistence.

use std::time::Duration;

use rhd_chat_api::{
    GetPluginStatesParams, PluginState, StateFormat, SubscribePluginStatesParams,
};
use rhd_chat_client::{ChatClient, PluginStateEvent};
use serde_json::{json, Value};
use tokio::sync::mpsc::unbounded_channel;

use rhd_plugin_commands::config::load_config;
use rhd_plugin_commands::plugin as cmd_plugin;
use rhd_plugin_commands::state::{STATE_KEY, STATE_SCHEMA};

const WAIT: Duration = Duration::from_secs(15);

/// Prompt file content referenced by the temp config — must never appear in
/// the published payload.
const PROMPT_CONTENT: &str = "PROMPT_CONTENT";

/// The exact payload the test config must produce: entries sorted by name,
/// command descriptions derived from the first described step, prompt steps
/// carrying role (+ description) but never file content.
fn expected_payload() -> Value {
    json!({
        "commands": [
            {
                "name": "bare",
                "steps": [ { "type": "prompt", "role": "user" } ]
            },
            {
                "name": "described",
                "description": "Insert the example prompt",
                "steps": [
                    {
                        "type": "prompt",
                        "role": "system",
                        "description": "Insert the example prompt"
                    }
                ]
            },
            {
                "name": "multi",
                "description": "Second step description",
                "steps": [
                    { "type": "chat_tags", "add": ["mcp:common"], "remove": ["pause"] },
                    {
                        "type": "prompt",
                        "role": "user",
                        "description": "Second step description"
                    }
                ]
            }
        ]
    })
}

/// Start a chat server on an ephemeral port backed by an in-memory DB (same
/// scaffolding as `commands_e2e_test.rs`, minus the AI provider — the state
/// push happens before any custom-event handling needs one).
async fn start_test_server() -> (u16, tokio::task::JoinHandle<()>) {
    let config = rhd_chat_server::config::Config {
        host: "127.0.0.1".to_string(),
        port: 0,
        db_path: ":memory:".to_string(),
        clear_pending_acks: false,
    };
    rhd_chat_server::server::start(config)
        .await
        .expect("Failed to start chat server")
}

/// Write the commands config + prompt file into a temp dir; returns the
/// config path.
fn write_config(tmp: &tempfile::TempDir) -> String {
    std::fs::create_dir_all(tmp.path().join("commands")).expect("mkdir commands");
    std::fs::write(
        tmp.path().join("commands/prompt.md"),
        PROMPT_CONTENT,
    )
    .expect("write prompt.md");

    let yaml = r#"
commands:
  multi:
    - type: chat_tags
      add: [mcp:common]
      remove: [pause]
    - type: prompt
      prompt: ./commands/prompt.md
      description: Second step description
  described:
    type: prompt
    role: system
    prompt: ./commands/prompt.md
    description: Insert the example prompt
  bare: ./commands/prompt.md
"#;
    let config_path = tmp.path().join("commands-config.yaml");
    std::fs::write(&config_path, yaml).expect("write commands config");
    config_path.to_str().unwrap().to_string()
}

#[tokio::test]
async fn run_plugin_publishes_commands_state() {
    let (port, _server) = start_test_server().await;
    let url = format!("ws://127.0.0.1:{}/", port);

    let tmp = tempfile::TempDir::new().expect("Failed to create temp dir");
    let registry = load_config(&write_config(&tmp))
        .unwrap_or_else(|e| panic!("commands config must load: {e}"));

    // Observer: subscribed to plugin states BEFORE the plugin starts pushing.
    let observer = ChatClient::connect(&url).await.expect("observer connect");
    observer
        .subscribe_plugin_states(SubscribePluginStatesParams { states: vec![] })
        .await
        .unwrap();
    let (tx, mut rx) = unbounded_channel::<PluginState>();
    let _state_token = observer.on_plugin_state_event(move |event| {
        let tx = tx.clone();
        async move {
            if let PluginStateEvent::Changed(data) = event {
                let _ = tx.send(data.state);
            }
        }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let plugin_url = url.clone();
    let plugin_task = tokio::spawn(async move {
        // run_plugin only returns on fatal startup errors; it otherwise loops forever.
        let _ = cmd_plugin::run_plugin(&plugin_url, "commands", registry).await;
    });

    // 1. The push arrives through the live event pipeline.
    let state = loop {
        let state = tokio::time::timeout(WAIT, rx.recv())
            .await
            .expect("timed out waiting for pluginStateChanged")
            .expect("state channel closed");
        if state.key == STATE_KEY {
            break state;
        }
    };

    assert_eq!(state.plugin_id, "commands");
    assert_eq!(state.key, STATE_KEY);
    assert_eq!(state.schema, STATE_SCHEMA);
    assert_eq!(state.format, StateFormat::Json);
    assert_eq!(state.version, 1, "first push must be version 1");

    let content: Value = serde_json::from_str(&state.content).unwrap();
    assert_eq!(content, expected_payload());
    assert!(
        !state.content.contains(PROMPT_CONTENT),
        "prompt file content must never be published"
    );

    // 2. The same state is queryable via getPluginStates (persisted, live).
    let stored = observer
        .get_plugin_states(GetPluginStatesParams {
            plugin_id: Some("commands".to_string()),
            schema: Some(STATE_SCHEMA.to_string()),
        })
        .await
        .unwrap();
    assert_eq!(stored.states.len(), 1, "exactly one commands state");
    assert_eq!(stored.states[0].content, state.content);
    assert_eq!(stored.states[0].version, state.version);

    plugin_task.abort();
}
