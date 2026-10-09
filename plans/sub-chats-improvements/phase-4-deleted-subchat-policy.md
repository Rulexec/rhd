# Phase 4: Deleted-Subchat Policy — Not-Found Error Answers Instead of Eternal Parking

> Parent index: [`README.md`](README.md) · fixes review issue #6

## Overview

A deleted subchat currently parks its callers forever:

- `Watcher::register_or_complete` (`watcher.rs`) treats a failed state fetch —
  including a definitive `CHAT_NOT_FOUND` — as transient: it logs *"waiting
  for the next state change"* and keeps the waiter. A deleted chat never has
  a next state change: the waiter leaks in the map and the caller's tool call
  stays unanswered with zero feedback.
- The monitor's `ChatDeleted` handling (`chat_monitor.rs`) silently drops the
  chat from its state map — the watcher is never told, so waiters registered
  on a subchat that gets deleted *while parked* also stay forever.

This is inconsistent with the plugin's own contract: the status/await tools
answer `chat <id> not found` as an error when the target is missing. The
no-timeout policy (operator un-sticks hung subchats) remains — but a
*deletion* is terminal, not hung.

**Fix (three parts):**

1. `Waiter` learns which tool it answers (`tool_name`), so error answers can
   be formatted per the Wire Contract.
2. `register_or_complete` distinguishes not-found from transient errors:
   not-found → drain the waiters answering each
   `{tool_name} error: chat <id> not found`; transient → keep waiting (as
   today).
3. `ChatMonitor` gains an `on_chat_removed` callback fired on `ChatDeleted`;
   the watcher subscribes and purges the deleted subchat's waiters with the
   same error answer.

**Scope in:** `watcher.rs`, `handler/flows.rs` (registration sites + expose
the not-found mapping), `chat_monitor.rs` (removal callbacks), `plugin.rs`
(wiring), tests in both crates, docs.
**Scope out:** behavior for deleted *caller* chats (answers fail, waiters
dropped — unchanged, documented); timeouts of any kind; `ai_completions:error`
tag semantics.

**Dependencies:** none of phases 1–3. Touches `chat_monitor.rs` before
phases 5–6 do — sequential order keeps the diffs clean.

## Wire Contract (fixed)

| Situation | Old behavior | New behavior |
|---|---|---|
| `register_or_complete` fetch → `CHAT_NOT_FOUND` | log + wait forever | answer waiter(s) `rhd_sub_chat error: chat <id> not found` (or `rhd_sub_chat_await error: …`), remove them |
| `register_or_complete` fetch → transient error (timeout, disconnect) | log + wait for next state change | unchanged |
| `chatDeleted` for a subchat with parked waiters | nothing (waiters leak) | same error answer as above, waiters removed |
| Subchat hung on `ai_completions:error` / operator-paused | parked, no timeout | unchanged (no-timeout policy) |

Error-answer format mirrors the existing status/await rejection wording
exactly (single line, `{tool} error: ` prefix) — byte-identical to
`flows::ensure_direct_child`'s `chat <id> not found` fragment.

## Files to Modify

### 1. `plugins/rhd_plugin_sub_chat/src/watcher.rs`

**Extend `Waiter`:**

```rust
#[derive(Debug, Clone)]
pub struct Waiter {
    pub parent_chat_id: i64,
    pub tool_call_id: String,
    /// Which tool call this waiter answers — "rhd_sub_chat" for sync spawns,
    /// "rhd_sub_chat_await" for awaits. Deletion error answers are formatted
    /// per this name (Wire Contract).
    pub tool_name: String,
}
```

Update the two construction sites (see flows changes below).

**Add the purge helper** (next to `drain_and_answer`, same take-once shape):

```rust
/// Answer every waiter parked on `sub_chat_id` with a not-found error and
/// remove them — the subchat was deleted; no completion will ever come.
/// Same take-before-answer discipline as `drain_and_answer`, so a concurrent
/// completion drain or re-registration cannot double-fire.
pub(crate) async fn purge_as_deleted(&self, sub_chat_id: i64) {
    let Some(waiters) = self.waiters.write().await.remove(&sub_chat_id) else {
        return;
    };
    for waiter in waiters {
        let message = format!("{} error: chat {sub_chat_id} not found", waiter.tool_name);
        match self
            .guards
            .answer_once(&self.client, waiter.parent_chat_id, &waiter.tool_call_id, message)
            .await
        {
            Ok(true) => tracing::info!(
                sub_chat_id, parent_chat_id = waiter.parent_chat_id,
                tool_call_id = %waiter.tool_call_id,
                "answered parked call: subchat deleted"
            ),
            Ok(false) => tracing::debug!(
                sub_chat_id, tool_call_id = %waiter.tool_call_id,
                "skipped duplicate deletion answer"
            ),
            Err(e) => tracing::error!(
                sub_chat_id, parent_chat_id = waiter.parent_chat_id,
                tool_call_id = %waiter.tool_call_id, error = %e,
                "failed to answer deletion error; dropping waiter"
            ),
        }
    }
}
```

**Modify `register_or_complete`'s error arm:** replace the single
`Err(e) =>` branch with:

```rust
Err(e) if reply::is_not_found(&e) => {
    tracing::info!(
        sub_chat_id,
        "watcher: subchat no longer exists; answering parked calls with not-found"
    );
    self.purge_as_deleted(sub_chat_id).await;
    return;
}
Err(e) => {
    tracing::error!(
        sub_chat_id, error = %e,
        "watcher: failed to fetch subchat state after registering waiter; waiting for the next state change"
    );
    return;
}
```

**Extend `install`** to also take the removal signal — see the monitor change
below; the plugin wires both hooks. Keep `install`'s signature
`(chat_monitor, watcher)` and add the removal subscription inside it so all
watcher wiring stays in one function:

```rust
// Inside watcher::install, after the state-change hook:
chat_monitor
    .on_chat_removed(move |chat_id| {
        let watcher = Arc::clone(&watcher_for_removal);
        tokio::spawn(async move {
            // Unconditional purge: no-op when nothing is parked on it.
            watcher.purge_as_deleted(chat_id).await;
        });
    })
    .await;
```

### 2. `plugins/rhd_plugin_sub_chat/src/handler/flows.rs`

- Make the not-found mapping shared: move `is_not_found` from a private
  `flows` fn to `pub(crate) fn is_not_found` in **`reply.rs`** (it is an
  error-classification helper, not flow logic; `watcher.rs` and `flows.rs`
  both use it). Keep the doc comment; update the two existing call sites
  (`ensure_direct_child`).
- Set `tool_name` at both registration sites:
  - `spawn_flow` sync arm → `tool_name: "rhd_sub_chat".to_string()`
  - `await_flow` park arm → `tool_name: tool.to_string()` (already the
    caller's tool string).

### 3. `packages/rhd_chat_client/src/chat_monitor.rs`

**Add removal callbacks** (mirror `state_change_callbacks`):

```rust
removed_callbacks: Arc<RwLock<Vec<Box<dyn Fn(i64) + Send + Sync + 'static>>>>,
```

Initialize in `new`; fire in the `ChatsListEvent::ChatDeleted` arm right
after `states.write().await.remove(&data.chat_id)`:

```rust
ChatsListEvent::ChatDeleted(data) => {
    states.write().await.remove(&data.chat_id);
    let cbs = removed_callbacks.read().await;
    for cb in cbs.iter() {
        cb(data.chat_id);
    }
}
```

**Register API** (next to `on_chat_state_change`):

```rust
/// Register a callback notified when a monitored chat is deleted.
/// The callback receives the chat id; it is sync (fire-and-forget) —
/// subscribers spawn their own work.
pub async fn on_chat_removed<F>(&self, callback: F)
where
    F: Fn(i64) + Send + Sync + 'static,
{
    self.removed_callbacks.write().await.push(Box::new(callback));
}
```

### 4. `plugins/rhd_plugin_sub_chat/src/plugin.rs`

No change if the removal subscription lives inside `watcher::install`
(recommended — one wiring site). If `install`'s signature grows instead,
update its single call here.

## Tests

**Unit (inline in `watcher.rs` tests):**
- `is_not_found` classification (also move/extend the mapping tests if any
  exist in `flows`): `ClientError::Server { code: CHAT_NOT_FOUND }` → true;
  other server codes, timeouts, `ConnectionClosed` → false.

**Integration — `plugins/rhd_plugin_sub_chat/tests/status_await_test.rs`
(production dispatch harness used by this suite):**

1. `deleted_subchat_parks_then_answers_not_found`: park an
   `rhd_sub_chat_await` call on a pending (paused) subchat B; delete B via
   the raw client; assert A's tool call is answered with the exact single
   line `rhd_sub_chat_await error: chat <B> not found`, and
   `watcher.watched_ids()` no longer contains B.
2. `await_registered_on_already_deleted_subchat_answers_immediately`: delete
   B first, then dispatch the await call; assert the same error answer
   immediately (this exercises the `register_or_complete` not-found arm —
   the direct-child `getChat` in `await_flow` already rejects with the same
   wording, so this test pins that the *fast path* stays byte-identical; the
   interesting assertion is that no waiter is left behind).
3. `sync_spawn_waiter_answered_when_subchat_deleted`: park a sync
   `rhd_sub_chat` call on an activated-but-running B; delete B; assert the
   `rhd_sub_chat error: chat <B> not found` answer (this waiter type is the
   one only the watcher holds — the deletion purge path, not
   `ensure_direct_child`).

**Client crate — `packages/rhd_chat_client/tests/`** (first test file for
the crate is created in phase 5; if phase 5 has not landed yet, create
`tests/chat_monitor_test.rs` here with the shared bootstrap below and let
phase 5 extend it):

- `on_chat_removed_fires_for_deleted_chat`: in-memory server (`:memory:` DB,
  port 0 — same recipe as `plugins/rhd_plugin_sub_chat/tests/common/bootstrap.rs::start_chat_server`,
  duplicated as a small local helper or shared via a `rhd_chat_client`
  dev-dependency on `rhd_chat_server` — **dev-dependency only**;
  `rhd_chat_server` already depends on `rhd_chat_client`, and Cargo permits
  dev-dependency cycles); client A builds a monitor; client B creates a
  chat; wait until the monitor knows it (poll `get_chat_state`); B deletes
  it; assert the `on_chat_removed` callback fires with the right id within
  the poll timeout. Use a `tokio::sync::oneshot` in the callback →
  `timeout(WAIT, rx)` assertion (no fixed sleeps, per the e2e conventions).

Run: `cargo test -p rhd_plugin_sub_chat -p rhd_chat_client`.

## Implementation Notes

1. **Take-once everywhere:** `purge_as_deleted` copies `drain_and_answer`'s
   remove-under-one-write-lock-before-answering shape, so a completion drain
   racing a deletion purge cannot double-answer; `answer_once` remains the
   final backstop.
2. **Why answer errors instead of dropping waiters silently:** the parked
   tool call belongs to the *model's* loop — silence means a permanently
   hung conversation; the error lets the model (or user) react, e.g. respawn
   a replacement subchat. This matches the existing rejection philosophy:
   "every rejected status/await call still gets its error answer".
3. **`on_chat_removed` fires for every deleted chat**, watched or not — the
   watcher's purge is a no-op when nothing is parked; a contains-key
   pre-check would add an await inside the sync callback for no gain.
4. **Monitor cleanup out of scope:** the deleted chat's per-chat event
   subscription token stays in `chat_tokens` (pre-existing leak, noted in
   the review); do not fix it here.
5. **Keep the misleading-log fix:** the old
   "waiting for the next state change" log now applies only to genuinely
   transient errors — its wording stays accurate without changes.

## Documentation

- `plugins/rhd_plugin_sub_chat/README.md` — Error Handling + the watcher
  bullet: describe the deletion policy (terminal not-found error answers;
  no-timeout policy unchanged for hung chats).
- `memory/features/plugins.md` — sub-chat "Completion" section: add the
  deletion sentence; keep "There are no timeouts anywhere" but scope it to
  chats that still exist.

## Dependencies

- **Requires:** none of 1–3.
- **Blocks:** nothing, but land before phase 5 so both edit `chat_monitor.rs`
  on top of a committed base.
