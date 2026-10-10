//! Unit tests for the `commands:1` state payload.

use serde_json::{json, Value};

use super::*;

/// Write a commands config (plus its prompt files) into a fresh temp dir and
/// load it — the only public way to build a [`CommandRegistry`].
fn registry_from(yaml: &str, files: &[(&str, &str)]) -> CommandRegistry {
    let dir = tempfile::TempDir::new().unwrap();
    for (path, content) in files {
        let full = dir.path().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, content).unwrap();
    }
    let config_path = dir.path().join("config.yaml");
    std::fs::write(&config_path, yaml).unwrap();
    crate::config::load_config(config_path.to_str().unwrap()).unwrap()
}

fn parse_payload(registry: &CommandRegistry) -> Value {
    serde_json::from_str(&payload_json(registry)).unwrap()
}

fn entry_names(payload: &Value) -> Vec<&str> {
    payload["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect()
}

#[test]
fn test_payload_sorted_with_derived_descriptions() {
    // A multi-step command whose first step is undescribed derives its
    // command-level description from the first described step.
    let registry = registry_from(
        r#"
commands:
  zeta:
    type: chat_tags
    add: [some_tag]
  alpha:
    - type: message_tags
      add: [some_tag]
    - type: prompt
      prompt: ./commands/prompt.md
      description: Second step description
"#,
        &[("commands/prompt.md", "content")],
    );

    let payload = parse_payload(&registry);

    // HashMap iteration order is arbitrary; the payload must still be sorted.
    assert_eq!(entry_names(&payload), vec!["alpha", "zeta"]);
    let alpha = &payload["commands"][0];
    assert_eq!(alpha["description"], json!("Second step description"));
    assert_eq!(
        alpha["steps"],
        json!([
            { "type": "message_tags", "add": ["some_tag"], "remove": [] },
            { "type": "prompt", "role": "user", "description": "Second step description" },
        ])
    );
    // Undescribed commands omit the field entirely.
    let zeta = &payload["commands"][1];
    assert!(zeta.get("description").is_none());
    assert_eq!(
        zeta["steps"],
        json!([{ "type": "chat_tags", "add": ["some_tag"], "remove": [] }])
    );
}

#[test]
fn test_payload_bare_path_command() {
    // The shorthand contributes a single undescribed user prompt step —
    // and never any file content.
    let registry = registry_from(
        "commands:\n  bare: ./commands/prompt.md\n",
        &[("commands/prompt.md", "SECRET PROMPT CONTENT")],
    );

    let payload = parse_payload(&registry);

    assert_eq!(entry_names(&payload), vec!["bare"]);
    let bare = &payload["commands"][0];
    assert!(bare.get("description").is_none());
    assert_eq!(bare["steps"], json!([{ "type": "prompt", "role": "user" }]));
    assert!(
        !payload_json(&registry).contains("SECRET PROMPT CONTENT"),
        "prompt file content must never be published"
    );
}

#[test]
fn test_payload_step_shapes() {
    // All three step shapes serialize with their fields; tag steps always
    // carry add/remove arrays, prompt steps only role (+ description).
    let registry = registry_from(
        r#"
commands:
  chat_described:
    type: chat_tags
    add: [mcp:common]
    remove: [pause]
    description: Enable MCP servers on this chat
  msg_described:
    type: message_tags
    remove: [stale]
    description: Drop the stale marker
  prompt_described:
    type: prompt
    role: system
    prompt: ./commands/prompt.md
    description: Insert the example prompt
"#,
        &[("commands/prompt.md", "content")],
    );

    let payload = parse_payload(&registry);

    assert_eq!(
        entry_names(&payload),
        vec!["chat_described", "msg_described", "prompt_described"]
    );
    let chat = &payload["commands"][0];
    assert_eq!(chat["description"], json!("Enable MCP servers on this chat"));
    assert_eq!(
        chat["steps"],
        json!([{
            "type": "chat_tags",
            "add": ["mcp:common"],
            "remove": ["pause"],
            "description": "Enable MCP servers on this chat",
        }])
    );
    let msg = &payload["commands"][1];
    assert_eq!(
        msg["steps"],
        json!([{
            "type": "message_tags",
            "add": [],
            "remove": ["stale"],
            "description": "Drop the stale marker",
        }])
    );
    let prompt = &payload["commands"][2];
    assert_eq!(prompt["description"], json!("Insert the example prompt"));
    assert_eq!(
        prompt["steps"],
        json!([{ "type": "prompt", "role": "system", "description": "Insert the example prompt" }])
    );
}

#[test]
fn test_payload_derived_description_skips_empty_strings() {
    // An explicitly empty description is not "described": derivation moves on
    // to the next step, and a command with only empty descriptions omits the
    // field.
    let registry = registry_from(
        r#"
commands:
  skipper:
    - type: chat_tags
      add: [some_tag]
      description: ""
    - type: prompt
      prompt: ./commands/prompt.md
      description: Real description
  all_empty:
    type: chat_tags
    add: [some_tag]
    description: ""
"#,
        &[("commands/prompt.md", "content")],
    );

    let payload = parse_payload(&registry);

    assert_eq!(entry_names(&payload), vec!["all_empty", "skipper"]);
    let skipper = &payload["commands"][1];
    assert_eq!(skipper["description"], json!("Real description"));
    // The empty step description is serialized (explicit config), but the
    // derived command description skipped it.
    assert_eq!(skipper["steps"][0]["description"], json!(""));
    let all_empty = &payload["commands"][0];
    assert!(all_empty.get("description").is_none());
}

#[test]
fn test_payload_empty_registry() {
    let registry = registry_from("commands: {}\n", &[]);
    assert!(registry.is_empty());
    assert_eq!(parse_payload(&registry), json!({ "commands": [] }));
}

#[test]
fn test_state_constants() {
    assert_eq!(STATE_KEY, "commands");
    assert_eq!(STATE_SCHEMA, "commands:1");
}
