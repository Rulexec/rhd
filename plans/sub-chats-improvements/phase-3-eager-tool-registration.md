# Phase 3: Eager Tool Registration — Cover Pre-Existing Chats at Startup

> Parent index: [`README.md`](README.md) · fixes review issue #3

## Overview

`ChatMonitor::new`'s initial snapshot populates chat state **without firing
`on_chat_state_change` callbacks** (`packages/rhd_chat_client/src/chat_monitor.rs`,
"Fetch initial chat list"). The plugin therefore registers the three sub-chat
tools only when a chat *changes state* — for a pre-existing idle chat that is
its first post-startup message. That message also triggers `ai_completions`,
which fetches the chat's tools at request-build time
(`rhd_plugin_ai_completions/src/ai_request.rs`, "Fetch tools for this chat").
Both react to the same state change with no ordering guarantee: when
`ai_completions` wins, the chat's **first AI request goes out without the
sub-chat tools** — the model cannot delegate on turn one. It self-heals on the
next turn, but turn one is often the only turn that matters for a delegation
decision.

**Fix:** an eager startup pass in the plugin that calls `addTools` for every
chat in the monitor snapshot, before the plugin declares itself ready. The
existing state-change registration stays as the fallback for chats created
later (and for `addTools` failures). Both paths share one extracted helper.

**Scope in:** `plugin.rs` (extract helper + startup pass), integration test,
README wording.
**Scope out:** any `rhd_chat_client` change (the callback-less snapshot is a
monitor design fact this phase works *with*, not against); ai_completions
request-building changes.

**Dependencies:** none (phases 1–2 are independent; land this third).

## Files to Modify

### 1. `plugins/rhd_plugin_sub_chat/src/plugin.rs`

**Extract the registration body** from the `on_chat_state_change` callback
into a shared async fn (place it below `run_plugin`, next to
`parse_tool_definitions`):

```rust
/// Register the three sub-chat tools for `chat_id` unless already done.
/// Shared by the live state-change callback and the eager startup pass —
/// one registration path, one retry policy (a failed chat stays
/// uninitialized and is retried on its next state change).
async fn register_tools_for_chat(
    client: &Arc<ChatClient>,
    templates: &Arc<Templates>,
    initialized_chats: &Arc<RwLock<HashSet<i64>>>,
    chat_id: i64,
) {
    {
        let initialized = initialized_chats.read().await;
        if initialized.contains(&chat_id) {
            return;
        }
    }

    let tools: Vec<ToolDefinition> = match parse_tool_definitions(templates) {
        Ok(tools) => tools,
        Err(e) => {
            tracing::error!(chat_id, error = %e, "failed to parse tool definitions");
            return;
        }
    };

    tracing::info!(chat_id, "registering sub-chat tools");
    if let Err(e) = client.add_tools(AddToolsParams { chat_id, tools }).await {
        tracing::error!(chat_id, error = %e, "failed to register tools");
        return; // retry on the next state change for this chat
    }

    let mut initialized = initialized_chats.write().await;
    initialized.insert(chat_id);
    tracing::info!(chat_id, "sub-chat tools registered");
}
```

The existing callback body becomes a `tokio::spawn` calling this helper —
behavior identical to today.

**Add the eager pass** immediately **after** the `on_chat_state_change`
registration block and **before** the `HandlerCtx` / watcher construction:

```rust
// Eager pass for pre-existing chats: the monitor's initial snapshot fires
// no callbacks, so idle chats would stay unregistered until their next
// state change — and the first state change is usually the first user
// message, racing ai_completions' request-time getTools. Registering
// everything up front removes the race without any coordination protocol.
// Concurrent state-change registrations for the same chat are harmless:
// the initialized set + server-side INSERT OR REPLACE make it idempotent.
for chat_id in chat_monitor.get_chat_ids().await {
    register_tools_for_chat(&client, &templates, &initialized_chats, chat_id).await;
}
```

**Ordering rationale:** after `subscribe_to_all_chats` + callback
registration (chats created while this loop runs also get live events → the
callback retries what the pass missed), before the tool-call subscription /
watcher / recovery (registration is a pure prerequisite — no event the later
stages react to depends on it, and recovery may unpause chats whose next
state change then flows through the already-registered callback).

### 2. `plugins/rhd_plugin_sub_chat/tests/integration_test.rs`

New test `pre_existing_idle_chat_gets_tools_without_state_change` (uses the
existing bare-server harness from this file):

1. Start chat server; create chat A via a raw client; **do not touch it
   further** (no messages, no tag updates).
2. Spawn `plugin::run_plugin` (existing pattern in this suite) and wait for
   readiness the way the suite already does (plugin visible in `getPlugins` /
   the ack probe — reuse the file's helper).
3. Assert `getTools(A)` contains exactly the three tool names
   (`rhd_sub_chat`, `rhd_sub_chat_status`, `rhd_sub_chat_await`) — with **no
   state change on A** after plugin start. Before this phase, this assertion
   fails: A only becomes registered after its first message.

Also extend the existing "chats created while running register immediately"
test with one assertion that the eager pass did **not** double-register:
after forcing a state change on A (e.g. a tag update), `getTools(A)` still
lists each tool once.

## Tests

Covered above — one new integration test plus a no-duplication assertion.
No new unit tests (the helper is a code-motion of the existing callback body;
its retry semantics are unchanged and covered by the existing registration
tests).

Run: `cargo test -p rhd_plugin_sub_chat`.

## Implementation Notes

1. **Why a plugin-side pass instead of firing callbacks from the monitor
   snapshot:** the monitor's silent snapshot is used by several plugins; the
   sub-chat need is specific (registration must complete before the chat's
   next *message*, not merely before its next *event*). Fixing it locally
   avoids a behavioral change for every monitor consumer; if a second plugin
   grows the same need, hoisting the pass into the monitor is the follow-up.
2. **`get_chat_ids` is the startup snapshot**, so chats created after monitor
   construction but before the pass may appear in it *or* arrive via
   `chatCreated` — both paths converge on the same helper and the same
   initialized set, so a chat can only ever be over-registered harmlessly
   (server-side `INSERT OR REPLACE`), never missed.
3. **The race is closed, not coordinated:** after the pass, every chat that
   existed at startup has its tools *before* any user message can trigger
   `ai_completions`. Chats created *after* startup register on `chatCreated`
   (monitor fetch + double callback fire), which lands well before a user can
   type in them.
4. **Startup latency:** one `addTools` per existing chat, sequential. At
   current chat counts this is negligible; if it ever matters, bound the
   fan-out (`futures::stream::iter(...).for_concurrent(8, …)`) — do not
   parallelize unbounded.

## Documentation

- `plugins/rhd_plugin_sub_chat/README.md` — Trigger Conditions: replace
  "pre-existing chats are picked up on their next state change" with the
  eager-pass description; note the fallback-on-failure semantics.
- `memory/features/plugins.md` — sub-chat section: tools are registered for
  all existing chats at plugin startup and at chat creation.

## Dependencies

- **Requires:** none.
- **Blocks:** nothing; independent of phases 1–2 and 4–7.
