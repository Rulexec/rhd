# Phase 2: Ack Subscription Ordering — Live Handler Before Pending Drain

> Parent index: [`README.md`](README.md) · fixes review issue #4

## Overview

Every plugin that acknowledges custom events registers its live
`on_custom_event` handler **after** draining `getPendingAcks`. Events
broadcast in that window — most critically `ai_completions:preRequest` /
`ai_completions:preDrainQueue`, which fire exactly when a chat starts moving —
are in neither the pending-acks snapshot nor the live subscription, so the
plugin never acks them. The sender's all-plugin ack wait parks for its 30 s
timeout and then errors the chat (`ai_completions:error`). This is precisely
the failure mode `memory/development.md` ("Every Plugin Must Acknowledge Live
Custom Events") attributes to the `rhd_plugin_choice` incident — the startup
drain alone was never sufficient, and the *ordering* still leaves a gap.

**Fix:** in every affected plugin, move the live `on_custom_event`
registration **above** the `getPendingAcks` drain. The resulting double-acks
(an event delivered live that also appears in the pending snapshot) are
harmless: the server re-stores the ack and re-broadcasts
`customEventAcknowledged`, and ack waiting is set-based.

**Affected plugins** (verified — all drain first, subscribe second):
`rhd_plugin_sub_chat`, `rhd_plugin_mcp`, `rhd_plugin_system_prompt`,
`rhd_plugin_todo_list`, `rhd_plugin_choice`, `rhd_plugin_commands`.
`rhd_plugin_ai_completions` only *sends* custom events and has no
`on_custom_event` — excluded.

**Scope in:** the six `plugin.rs` files (pure code motion + comment), a shared
guard test convention, README wording where the ordering is described.
**Scope out:** any change to ack semantics, server behavior, or the plugins'
ack *policy* (rejection decisions etc. stay untouched).

**Dependencies:** none. Independent of all other phases.

## The Fix (same in all six plugins)

In each `plugins/<name>/src/plugin.rs`, take the existing `on_custom_event`
registration block and move it to **immediately after** `register_plugin`
succeeds, **before** the `get_pending_acks` call. Example for
`rhd_plugin_sub_chat/src/plugin.rs` (current: drain at lines ~68-83,
subscription at ~91-107 — the same shape exists in the other five):

```rust
client
    .register_plugin(RegisterPluginParams { /* … */ })
    .await
    .map_err(|e| PluginError::Registration(e.to_string()))?;

// Live ack subscription FIRST, pending drain second. The reverse order leaves
// a window in which a broadcast event (e.g. ai_completions:preDrainQueue) is
// in neither the pending snapshot nor the live subscription — never acked,
// the sender parks for its timeout and errors the chat. A double-ack (event
// seen live AND still in the pending list) is harmless: the server re-stores
// the ack and re-broadcasts customEventAcknowledged, and ack waiting is
// set-based. See memory/development.md "Every Plugin Must Acknowledge Live
// Custom Events".
let client_for_events = Arc::clone(&client);
let _custom_event_token = client.on_custom_event(move |event| {
    /* … unchanged ack body … */
});

// Drain pending acks so pre-startup coordination is never blocked by us.
let pending_acks = client
    .get_pending_acks(GetPendingAcksParams {})
    .await
    .map_err(|e| PluginError::PendingAcks(e.to_string()))?;
/* … unchanged drain loop … */
```

Per-plugin specifics to preserve while moving code:

| Plugin | Live handler location today | Note |
|---|---|---|
| `rhd_plugin_sub_chat/src/plugin.rs` | ~91-107 | acks everything unhandled |
| `rhd_plugin_mcp/src/plugin.rs` | ~134 | acks; reacts to none live |
| `rhd_plugin_system_prompt/src/plugin.rs` | ~91 | token may be bound `let _ =` — keep binding style |
| `rhd_plugin_todo_list/src/plugin.rs` | ~232 | handler is further from the drain (other setup between) — move **only** the `on_custom_event` block above the drain, leave the rest of its setup in place |
| `rhd_plugin_choice/src/plugin.rs` | ~70 | guard test exists: `tests/custom_event_ack_test.rs` |
| `rhd_plugin_commands/src/plugin.rs` | ~69 | same pattern |

Watch for handler bodies that capture variables initialized *between* the old
drain and subscription sites (e.g. config or monitor handles in
`todo_list`/`commands`). If a capture is not yet initialized at the new
location, move only its *initialization* up, or keep the subscription where
captures allow but still ahead of `get_pending_acks` — the invariant that
matters is **subscription registered before the drain request is sent**.

## Tests

The gap itself is a race and cannot be asserted directly; the phase locks in
the two observable invariants instead:

1. **Existing guard tests stay green** — `rhd_plugin_sub_chat`'s
   `tests/custom_event_ack_test.rs` and the choice plugin's equivalent prove
   live events are acked; run all six plugins' suites:

   ```bash
   cargo test -p rhd_plugin_sub_chat -p rhd_plugin_mcp -p rhd_plugin_system_prompt \
     -p rhd_plugin_todo_list -p rhd_plugin_choice -p rhd_plugin_commands
   ```

2. **Double-ack is harmless (new, shared shape, add once per plugin that
   lacks it — minimal version in sub_chat):** in
   `plugins/rhd_plugin_sub_chat/tests/custom_event_ack_test.rs` add a test
   that acks the *same* event id twice from a registered plugin connection
   (raw `ack_custom_event` calls, no plugin process needed) and asserts both
   calls return success and the sender still observes exactly one
   acknowledging plugin. This pins the server behavior the reorder relies on.

3. **Startup-order regression guard (sub_chat only):** in the same test file,
   start the plugin against a server that already has one pending custom
   event for it, and additionally send a *second* event immediately after the
   plugin registers (poll `getPlugins` for visibility, then send). Assert
   **both** events are acked. Before the reorder, the second event could be
   lost (it is exactly the window event); after, it cannot — this is the
   closest observable proxy for the fixed gap.

## Implementation Notes

1. **Why not dedupe double-acks client-side:** the overlap window is one
   startup per process lifetime; the redundant round trips are bounded by the
   pending-event count and the server handles repeats idempotently
   (`custom_events.rs::ack_custom_event` re-stores and re-broadcasts). A
   client-side `HashSet` of acked ids would add state for no observable gain.
2. **The `choice` incident showed the failure is real, not theoretical:** the
   same 30 s park + `ai_completions:error` outcome. This phase closes the
   last ordering hole; the guard-test convention from that incident is
   extended in Tests above.
3. **No Wire Contract change:** ack ordering and idempotency were already
   server-guaranteed; this is purely client-side startup sequencing.

## Documentation

- `plugins/README.md` — "Acknowledging Unhandled Events" section: state the
  required ordering explicitly ("subscribe live **before** draining
  `getPendingAcks`") with the window rationale.
- `memory/development.md` — extend the "Every Plugin Must Acknowledge Live
  Custom Events" pattern with the ordering rule and the double-ack note.
- Affected plugin READMEs: one-line ordering note only where they describe
  their startup sequence.

## Dependencies

- **Requires:** none.
- **Blocks:** nothing. Safely parallelizable with phases 1 and 3, but the
  directory convention is sequential — implement after phase 1, before 3.
