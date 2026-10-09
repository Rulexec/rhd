# Phase 1: Duplicate Link Reuse — Converge on the Lowest-ID Subchat

> Parent index: [`README.md`](README.md) · fixes review issue #2

## Overview

`converge_spawn` currently reuses an existing subchat only when **exactly one**
chat carries the `sub_chat:call:<toolCallId>` link tag; with zero **or more than
one** matches it creates a new subchat — tagged with the *same* link tag
(`plugins/rhd_plugin_sub_chat/src/spawn.rs`, step 2 of the converge protocol).
Once a duplicate exists (create race across plugin instances, manual tag copy),
every subsequent replay of the same unresolved call adds **yet another** chat:
2 matches → create a 3rd → crash before answering → recovery finds 3 → creates a
4th — an unbounded chat-leak loop under crash-retry. It also contradicts
recovery's own duplicate policy (`recovery.rs::index_chats`: "duplicate link
tags keep the lowest chat id").

**Fix:** when any match exists, converge on the **lowest chat id** (creation
order — the same policy as `index_chats`), and never create while a match
exists. Duplicate matches are logged (kept vs ignored ids), not mutated.

**Scope in:** `spawn.rs` (converge step 2 + a pure selection helper), unit +
integration tests, plugin README wording.
**Scope out:** cleaning up / re-tagging the ignored duplicate chats (operator
action; see Implementation Notes), any recovery.rs change (its policy is
already lowest-id and stays).

**Dependencies:** none (first phase).

## Behavior Contract (fixed)

| Situation at converge step 2 | Old behavior | New behavior |
|---|---|---|
| 0 matches | create | create (unchanged) |
| 1 match | reuse it | reuse it (unchanged) |
| N > 1 matches | **create a new one** (leak amplification) | **reuse `min(id)`**, `warn!` listing kept + ignored ids |

## Files to Modify

### 1. `plugins/rhd_plugin_sub_chat/src/spawn.rs`

**Add pure helper** (next to `plan_missing_suffix`, above `converge_spawn`):

```rust
/// The subchat to converge on when link-tag matches exist: the lowest chat id
/// (creation order — the same policy as recovery's link index). `None` → no
/// match, the caller creates. Pure so the pathological-state policy is
/// unit-testable in isolation.
pub fn pick_existing_subchat(matches: &[rhd_chat_api::ChatSummary]) -> Option<&rhd_chat_api::ChatSummary> {
    matches.iter().min_by_key(|c| c.id)
}
```

**Modify converge step 2** — replace the `if matches.len() == 1 { … } else { … }`
branching with:

```rust
let (sub_chat_id, sub_chat_tags) = match spawn::pick_existing_subchat(&matches) {
    Some(summary) => {
        if matches.len() > 1 {
            let ignored: Vec<i64> = matches
                .iter()
                .map(|c| c.id)
                .filter(|id| *id != summary.id)
                .collect();
            tracing::warn!(
                tool_call_id = %plan.tool_call_id,
                kept_chat_id = summary.id,
                ignored_chat_ids = ?ignored,
                "multiple chats carry the link tag; converging on the lowest chat id"
            );
        }
        tracing::info!(
            sub_chat_id = summary.id,
            tool_call_id = %plan.tool_call_id,
            "reusing existing subchat for tool call"
        );
        (summary.id, summary.tags.clone())
    }
    None => {
        // … unchanged create block (NOTE(Phase 6) comment and all) …
    }
};
```

The subsequent queue-reconcile/unpause block is unchanged — it already keys off
`has_paused_tag(&sub_chat_tags)` of whichever chat was picked. Reconciling the
lowest-id paused duplicate is exactly the recovery-consistent outcome.

**Update the stale `NOTE(Phase 6)` comment** on the create block: the
live-vs-recovery create race is serialized by `AnswerGuards` claims *within one
process*; duplicates can still arise from two plugin instances or manual tag
copies, and this phase makes that state converge instead of amplifying.

### 2. `plugins/rhd_plugin_sub_chat/src/spawn/tests.rs`

**Add unit tests** for the helper:

```rust
#[test]
fn pick_existing_returns_none_for_no_matches() {
    assert!(pick_existing_subchat(&[]).is_none());
}

#[test]
fn pick_existing_returns_lowest_id_regardless_of_order() {
    // Feed summaries out of id order; the minimum id must win.
    let (a, b, c) = (summary(31, &["sub_chat:call:x", "paused"]),
                     summary(7,  &["sub_chat:call:x"]),
                     summary(12, &["sub_chat:call:x"]));
    let picked = pick_existing_subchat(&[a, b, c]).expect("matches exist");
    assert_eq!(picked.id, 7);
}
```

Add a small `fn summary(id: i64, tags: &[&str]) -> ChatSummary` test fixture
(the file's existing tests already build `Message` fixtures the same way).

## Tests

**Integration — extend `plugins/rhd_plugin_sub_chat/tests/sync_spawn_test.rs`**
(bare chat server + `handler::handle_spawn` driven directly, existing harness):

New test `duplicate_link_tags_converge_on_lowest_id`:

1. Set up caller chat A (raw client).
2. Pre-create **two** chats via `createChat`, both tagged
   `sub_chat:call:tcDup` plus `parent:<A>` / `root:<A>` / `paused`; give the
   **lower-id** one a correct partial seed queue (first of the two planned
   messages), leave the higher-id one with an empty queue.
3. Drive `handle_spawn` with a sync plan whose `tool_call_id = "tcDup"` and
   whose messages match the partial queue.
4. Assert:
   - `listChats` count for tag `sub_chat:call:tcDup` is still **2** — no third
     chat created;
   - the lower-id chat's queue is completed in order and its `paused` tag is
     gone (converged);
   - the higher-id chat is untouched (still `paused`, queue still empty);
   - A's tool call is unanswered (sync call parked — waiter registered),
     matching the existing park assertions in that file.

**Regression guard:** the existing `e2e_recovery_test.rs` crash scenarios must
stay green (they rely on the single-match reuse path, which is unchanged).

## Implementation Notes

1. **Why lowest id and not "most complete queue":** chat ids are assigned in
   creation order, so the lowest id is the original spawn attempt — the one
   recovery's link index already points at. Deterministic, policy-consistent,
   and no queue inspection needed.
2. **Ignored duplicates are left in place** on purpose: removing their link tag
   would mutate user-visible state the plugin did not create (manual copies) and
   complicate idempotence. They surface via the `warn!` on every converge and
   can be cleaned up by an operator. If the warn noise ever matters, a
   follow-up could strip the link tag from ignored duplicates once, at
   converge time — deliberately not in this phase.
3. **Idempotence preserved:** converge remains safe to replay from any crash
   point — picking a fixed (min-id) match makes the pick itself deterministic
   across replays, which the old create-on-N>1 path was not.

## Documentation

- `plugins/rhd_plugin_sub_chat/README.md` — Trigger Conditions step 3: replace
  "find the subchat by its link tag **or create it**" wording with the
  lowest-id reuse policy incl. the duplicate warning.
- `memory/features/plugins.md` — sub-chat section: one sentence noting
  duplicate link tags converge on the earliest subchat instead of creating more.

## Dependencies

- **Requires:** none.
- **Blocks:** nothing, but it should land **before** phase 7 (watchdog restarts
  make crash-replays of calls *more* frequent — exactly the leak amplifier this
  removes).
