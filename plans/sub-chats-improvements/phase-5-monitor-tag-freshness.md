# Phase 5: Monitor Tag Freshness — Every Refetch Updates Tags

> Parent index: [`README.md`](README.md) · fixes review issue #5

## Overview

The sub-chat completion predicate gates on the `ai_completions:running` /
`ai_completions:error` **tags** carried in the `ChatState` the monitor hands
to `on_chat_state_change` (`rhd_plugin_sub_chat/src/completion.rs`). But in
`packages/rhd_chat_client/src/chat_monitor.rs`, the per-chat event handlers
update only `messages` / `queued_messages_count` / `version` on refetch —
**`tags` are never refreshed** except through `ChatsListEvent::ChatUpdated`.
Three concrete staleness sources:

1. **Normal-event refetch blocks** (two copies: the handler registered inside
   the `ChatCreated` arm, and `subscribe_to_chat`'s handler) — tags stay at
   whatever the last `ChatUpdated` left them.
2. **Version-gap refetch blocks** (same two copies) — same omission.
3. **`ChatCreated`'s two state builds** use `data.chat.tags` (the event
   snapshot) instead of the tags from the `getChat` result it just fetched —
   the *second* fetch deliberately re-reads after subscribing, then discards
   the fresher tags.

If a `ChatUpdated` is ever missed, a stale `running`/`error` tag persists in
monitor state **forever** → `is_completed` never returns true → the watcher
never drains → the parent's tool call parks indefinitely under the
no-timeout policy. The fix makes every state refresh authoritative over
*all* mutable `ChatState` fields, tags included.

**Scope in:** `chat_monitor.rs` (extract one apply-helper, use it at every
refetch site), client-crate integration tests (creates the crate's
`tests/` directory), docs.
**Scope out:** event/subscription semantics, version-gating logic (untouched),
plugin code (it already consumes `ChatState` correctly).

**Dependencies:** phase 4 landed first (its `on_chat_removed` addition edits
the same file; this phase then rewrites the refetch sites on a committed
base). Creates `packages/rhd_chat_client/tests/` used again by phases 6–7.

## Files to Modify

### 1. `packages/rhd_chat_client/src/chat_monitor.rs`

**Add a pure apply-helper** (top of the file, under the `ChatState` struct —
pure so the field-completeness policy is unit-testable):

```rust
/// Overlay a fresh `getChat` result onto a tracked chat state. EVERY mutable
/// field is taken from the fetch — messages, queue count, version AND tags.
/// Tags are part of completion predicates downstream (e.g. the sub-chat
/// watcher's `ai_completions:running`/`error` gate), so a refetch that skips
/// them can freeze a stale gate value forever if a chatUpdated event was
/// missed. Pure: no locks, no client calls.
fn apply_fetch(state: &mut ChatState, result: &GetChatResult) {
    state.messages = result.messages.clone();
    state.queued_messages_count = result.queued_messages_count;
    state.tags = result.chat.tags.clone();
    state.version = result.chat.version;
}
```

**Use it at every refresh site** (behavioral change: tags now update):

| Site (current code) | Change |
|---|---|
| `ChatCreated` arm, first state build | build `ChatState { tags: chat_result.chat.tags.clone(), … }` (was `data.chat.tags.clone()`) |
| `ChatCreated` arm, post-subscribe re-fetch | same — use `latest_chat_result.chat.tags.clone()` (was `data.chat.tags.clone()`; this was the clearest bug: fresh data fetched, stale tags kept) |
| `ChatCreated`-embedded per-chat handler — version-gap refetch | replace the four field assignments with `apply_fetch(state, &chat_result)` |
| same handler — normal-event refetch | same replacement |
| `subscribe_to_chat` handler — version-gap refetch | same replacement |
| same handler — normal-event refetch | same replacement |
| `ChatUpdated` arm | build from `chat_result.chat.tags.clone()` instead of `data.chat.tags` for uniformity (the event summary is server-fresh today, but one source of truth is cheaper to reason about) |

The duplicated handler bodies (the `ChatCreated`-embedded copy vs
`subscribe_to_chat`'s) are pre-existing duplication — **do not** merge them
in this phase; keep the change mechanical so the diff is obviously
field-additive.

**Callback fan-out unchanged:** callbacks still fire after the state update
with the full refreshed `ChatState` clone.

### 2. `packages/rhd_chat_client/Cargo.toml`

Add dev-dependencies for the new test suite (dev-deps may cycle;
`rhd_chat_server` already depends on `rhd_chat_client`):

```toml
[dev-dependencies]
rhd_chat_server = { path = "../rhd_chat_server" }
tempfile = { workspace = true }
tokio = { workspace = true, features = ["macros", "rt-multi-thread", "time"] }
tracing-subscriber = { workspace = true }   # only if the tests opt into logs
```

(Align versions/features with how plugin crates declare the same dev-deps;
check the workspace root `Cargo.toml` first — most are already workspace
entries.)

## Tests

**New file `packages/rhd_chat_client/tests/chat_monitor_test.rs`** — first
integration suite of the crate. Shared bootstrap helpers (kept small and
local; other phases extend this file):

```rust
/// Ephemeral-port, in-memory chat server (same recipe as the sub-chat
/// plugin's tests/common/bootstrap.rs). The JoinHandle doubles as the
/// kill switch for later phases (abort()).
async fn start_server() -> (String, tokio::task::JoinHandle<()>) {
    let config = rhd_chat_server::config::Config {
        host: "127.0.0.1".to_string(),
        port: 0,
        db_path: ":memory:".to_string(),
        clear_pending_acks: false,
    };
    let (port, handle) = rhd_chat_server::server::start(config).await.unwrap();
    (format!("ws://127.0.0.1:{port}/"), handle)
}

const WAIT: std::time::Duration = std::time::Duration::from_secs(10);
```

1. **`refetch_after_tag_change_exposes_new_tags`** (the regression this phase
   fixes, observable end-to-end):
   - client A creates a `ChatMonitor` (subscribed to all chats); client B
     (plain `ChatClient`) creates chat C; poll A's `get_chat_state(C)` until
     present (convergence polling, no fixed sleeps).
   - B calls `updateChat` adding tag `t:1`; poll A's `get_chat_state(C)`
     until `tags` contains `t:1` (this part works today via `ChatUpdated`).
   - B calls `updateChat` removing `t:1` / adding `t:2`, then **immediately**
     `addMessage`; poll A's state for the new message, then assert
     `tags == ["t:2"]`-equivalent — i.e. the message-event refetch did not
     resurrect the removed tag. (Before the fix this assertion is racy-flaky
     rather than deterministic-red — acceptable as a canary; the deterministic
     lock is the unit test below plus the next test.)
2. **`state_change_callback_carries_fresh_tags`**: same setup; register
   `on_chat_state_change` capturing states into a
   `Arc<Mutex<Vec<ChatState>>>`; B: tag update, then message add; assert the
   last captured state's tags reflect the update (the sub-chat watcher's
   exact consumption path).
3. **Unit tests for `apply_fetch`** (inline in `chat_monitor.rs`): every
   field — including tags and version — is taken from the fetch result; a
   stale `ai_completions:running` tag in the old state is gone after apply.

Run: `cargo test -p rhd_chat_client`.

## Implementation Notes

1. **Why not fix this in the plugin** (re-fetch inside the watcher hook): the
   monitor's contract is "this is the chat's current state"; every consumer
   (frontend store, other plugins) inherits the staleness. Fixing the source
   is one change; refetching per consumer multiplies traffic and re-introduces
   the race the monitor exists to close. This is the confirmed approach from
   the review (user decision: fix in `rhd_chat_client`).
2. **Tags only change via `updateChat`** server-side, which broadcasts
   `chatUpdated` — on a healthy, ordered WebSocket connection the staleness
   needs a *missed* event (subscription-registration race around creation,
   future reconnect work). This phase makes recovery from any missed
   `chatUpdated` automatic: the next message/queue event of that chat
   self-heals the tags.
3. **The `ChatCreated` double-fetch stays** (it closes a different race —
   changes between initial fetch and `subscribeChat`); only its tag source
   changes.
4. **Clone cost:** `apply_fetch` clones the tag vector per refetch —
   negligible next to the messages vector it already cloned.

## Documentation

- `memory/protocols.md` — ChatMonitor section (if it documents state-refresh
  semantics; verify while implementing): note that tracked state (incl.
  tags) is authoritative from the latest `getChat` refetch.
- No plugin README changes (no plugin behavior change).

## Dependencies

- **Requires:** phase 4 committed (shared file); otherwise independent.
- **Blocks:** phases 6–7 extend the same new test file.
