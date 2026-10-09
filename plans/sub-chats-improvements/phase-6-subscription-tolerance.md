# Phase 6: Subscription Tolerance — `subscribe_to_all_chats` Skips Vanished Chats

> Parent index: [`README.md`](README.md) · fixes review issue #7

## Overview

`ChatMonitor::subscribe_to_all_chats` propagates the first per-chat
`subscribe_chat` failure (`chat_monitor.rs`):

```rust
for chat_id in chat_ids {
    self.subscribe_to_chat(chat_id).await?;   // ← fatal
}
```

A chat deleted between the monitor's snapshot and this loop makes the server
return `CHAT_NOT_FOUND` from `subscribeChat`
(`rhd_chat_server/src/handlers/subscription.rs`), so `subscribe_to_all_chats`
errors, and `rhd_plugin_sub_chat` maps that to `PluginError::Subscription` →
**the plugin aborts at startup**. It self-heals via the `rhd start`
supervisor restart, but it is an avoidable crash-loop trigger, and the
deleted chat's state entry is never cleaned up on the failure path.

**Fix:** per-chat subscribe failures are logged and skipped;
`subscribe_to_all_chats` returns `Ok(())` as long as the loop ran. On a
`CHAT_NOT_FOUND` failure the chat is also dropped from the tracked-state map
(it is gone; keeping the entry serves nobody — `get_chat_ids` consumers like
the sub-chat recovery scan would only re-discover the emptiness later).

**Scope in:** `chat_monitor.rs` (`subscribe_to_all_chats` body + one small
classification helper), one integration test in the crate's test file
(created by phase 5), docs.
**Scope out:** retry/backoff for transient subscribe failures (the next
state change or monitor rebuild covers them — see Notes); plugin-side
changes (none needed — the failure mode disappears).

**Dependencies:** phase 5 (test file + dev-deps exist). Small, mechanical.

## Files to Modify

### 1. `packages/rhd_chat_client/src/chat_monitor.rs`

**Replace the loop body** of `subscribe_to_all_chats`:

```rust
/// Subscribe to events for all monitored chats.
///
/// Per-chat failures are logged and skipped — most importantly a chat that
/// vanished between the monitor snapshot and this call (server answers
/// CHAT_NOT_FOUND): killing the whole monitor over a deleted chat turns a
/// benign race into a startup abort for every plugin using the monitor.
/// A not-found chat is dropped from the tracked state (it no longer exists);
/// any other failure leaves the state entry — its next state change, or the
/// next monitor construction, re-converges.
pub async fn subscribe_to_all_chats(&self) -> Result<(), ClientError> {
    let chat_ids: Vec<i64> = self.chat_states.read().await.keys().cloned().collect();

    for chat_id in chat_ids {
        if let Err(e) = self.subscribe_to_chat(chat_id).await {
            if is_chat_not_found(&e) {
                tracing::debug!(chat_id, error = %e, "chat vanished before subscribe; dropping from monitor");
                self.chat_states.write().await.remove(&chat_id);
            } else {
                tracing::warn!(chat_id, error = %e, "subscribe_to_chat failed; skipping chat");
            }
        }
    }

    Ok(())
}
```

**Add the classification helper** (nearby; mirrors the sub-chat plugin's
`reply::is_not_found` — the client crate cannot import the plugin's, and
duplicating five lines beats a new shared crate for one predicate):

```rust
/// True when the error is the server's structured CHAT_NOT_FOUND code — the
/// chat definitively does not exist (as opposed to timeouts/disconnects).
fn is_chat_not_found(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Server { code, .. }
            if *code == rhd_chat_api::ErrorCode::ChatNotFound.to_string()
    )
}
```

(If phase 4/5 work already introduced an equivalent helper in this crate,
use it instead of adding a second copy.)

**Do not change** `ChatMonitor::new`'s initial fetch loop — it already
tolerates per-chat failures (`if let Ok(...)`).

## Tests

**Extend `packages/rhd_chat_client/tests/chat_monitor_test.rs`** (created in
phase 5; same bootstrap helpers):

**`subscribe_to_all_chats_survives_deleted_chat`:**

1. Start server; client B creates chat C; create the monitor on client A
   (snapshot includes C).
2. Delete C via B.
3. Call `monitor.subscribe_to_all_chats().await` → **must return `Ok(())`**.
   - The race's two branches both pass, which is the point: either the
     monitor's `ChatDeleted` handler already removed C from the snapshot
     (loop never touches it), or the subscribe fails `CHAT_NOT_FOUND` and is
     skipped. Before this phase the second branch aborts with
     `Err(Server { CHAT_NOT_FOUND })`.
   - To make the interesting branch *likely*, do not poll for the deletion
     event first — call `subscribe_to_all_chats` immediately after the
     delete response.
4. Post-condition: create chat D via B; poll the monitor until it knows D
   (proves the monitor is still fully operational — the chats-list
   subscription survived); assert `get_chat_ids()` contains D.

Note in the test doc-comment that the test is intentionally branch-tolerant
(both orderings must yield `Ok`), so a future reader doesn't "fix" it into a
deterministic sleep.

Run: `cargo test -p rhd_chat_client`.

## Implementation Notes

1. **Why not retry transient failures:** `subscribe_chat` failures other
   than not-found mean the connection itself is sick; a retry loop here
   would duplicate what connection-level recovery (phase 7's watchdog →
   restart → fresh monitor) does more thoroughly. Log-and-skip keeps this
   phase minimal.
2. **Dropping the state entry on not-found** also unpins the sub-chat
   recovery scan (`chat_monitor.get_chat_ids()`) from revisiting a deleted
   chat every restart — its `getMessages` error-skip path remains as the
   safety net for deletions racing the scan itself.
3. **`subscribe_to_chat` stays private and fallible** — only the aggregate
   becomes tolerant; callers composing their own loops keep per-chat choice.

## Documentation

- `memory/architecture.md` — ChatMonitor section (verify the section exists
  while implementing): one sentence on the tolerate-and-skip subscription
  policy.

## Dependencies

- **Requires:** phase 5 (test infrastructure; shared file base).
- **Blocks:** nothing (phase 7 is independent of it).
