# Sub-Chats Improvements — Sub-Plan Index

Follow-up milestone to [`plans/sub-chats/`](../sub-chats/) (original feature, shipped) and
[`plans/rhd-plugin-sub-chat-grand-plan.md`](../rhd-plugin-sub-chat-grand-plan.md).
Each phase fixes one issue found in the sub-chat implementation review (2026-10);
phases are ordered for **sequential implementation** — implement, test, commit one
phase before starting the next.

## Issue → Phase Mapping

| Phase | File | Fixes | Where | Risk |
|---|---|---|---|---|
| 1 | [phase-1-duplicate-link-reuse.md](phase-1-duplicate-link-reuse.md) | Duplicate `sub_chat:call:` link tags no longer amplify — every replay created *another* subchat | `rhd_plugin_sub_chat` | Low |
| 2 | [phase-2-ack-subscription-ordering.md](phase-2-ack-subscription-ordering.md) | Custom events broadcast between `getPendingAcks` and the live `on_custom_event` registration were never acked → sender 30 s timeout + `ai_completions:error` | 6 plugins | Low |
| 3 | [phase-3-eager-tool-registration.md](phase-3-eager-tool-registration.md) | Pre-existing idle chats got the three tools only on their next state change; first AI request raced `addTools` vs `getTools` | `rhd_plugin_sub_chat` | Low |
| 4 | [phase-4-deleted-subchat-policy.md](phase-4-deleted-subchat-policy.md) | Deleted subchat parked the caller forever (waiter leak, misleading log) instead of answering a not-found error | `rhd_plugin_sub_chat` + `rhd_chat_client` | Medium |
| 5 | [phase-5-monitor-tag-freshness.md](phase-5-monitor-tag-freshness.md) | Monitor refetch paths never refreshed `tags` → stale `ai_completions:running`/`error` could park the watcher forever | `rhd_chat_client` | Medium |
| 6 | [phase-6-subscription-tolerance.md](phase-6-subscription-tolerance.md) | `subscribe_to_all_chats` treated a deleted-chat race as fatal → plugin aborted at startup | `rhd_chat_client` | Low |
| 7 | [phase-7-connection-loss-watchdog.md](phase-7-connection-loss-watchdog.md) | No mid-run reconnection: after connection loss the plugin was a silent zombie (waiters never drained, calls never answered). Now: plugin exits + `rhd start` becomes a fail-fast supervisor | `rhd_chat_client` + `rhd_plugin_sub_chat` + `rhd_app` | Medium |

## Ordering Rationale

- **Phases 1–3** are plugin-local, mutually independent, and low-risk — a warm-up
  that touches only `rhd_plugin_sub_chat`.
- **Phase 4** needs a small new `ChatMonitor` callback (`on_chat_removed`), so it
  bridges into `rhd_chat_client` territory.
- **Phases 5–6** fix the monitor itself (tag freshness, subscription tolerance).
- **Phase 7** changes process lifecycle (connection loss → plugin exit; `rhd
  start` stops the whole child set when any child exits — fail-fast, no
  respawn). It goes last deliberately: it is the biggest behavioral change
  and it *relies on* restart-time recovery being correct, which phases 1–6
  solidify. Phase 5 creates `rhd_chat_client`'s first integration test file,
  which phases 6 and 7 then extend.

## Decisions (from review, confirmed with user)

1. **Issue #1 fix = watchdog exit + fail-fast supervisor**, not transparent
   reconnect and not per-plugin respawn loops: `ChatClient` gains a
   connection-lost signal (`wait_closed`); the plugin exits on loss; `rhd
   start` stops all remaining children when any child exits (any status) and
   exits nonzero. An exited child is exceptional — the operator fixes the
   cause and restarts the whole set; startup recovery re-drives every
   unfinished sub-chat call. (`rhd start` landed as that fail-fast
   supervisor in phase 7, replacing its old sequential wait loop; restart
   remains an operator action — deliberately no respawn policy.)
2. **Issues #5/#7 fixed in `rhd_chat_client`** (the proper source), not worked
   around inside the plugin.
3. **Minor/cosmetic review items skipped** (in-memory `answered` set growth,
   sequential multi-tool-call processing, redundant `addTools` races) — remain
   recorded as observations in the review.

## Validation Gates (after every phase)

```bash
cargo test -p rhd_plugin_sub_chat        # phases 1–4, 7 (plugin side)
cargo test -p rhd_chat_client            # phases 4–7 (client side)
cargo test -p rhd_plugin_mcp -p rhd_plugin_choice -p rhd_plugin_commands \
  -p rhd_plugin_system_prompt -p rhd_plugin_todo_list   # phase 2
mise run check                            # compile + warnings
```

Commits: one per phase, lowercase summary (e.g. `reuse lowest-id subchat on duplicate link tags`).
