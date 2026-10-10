# Fix Stream Event Duplication (Backend + Frontend + Seq Hardening)

## Goal

Eliminate duplicated `streamChunk` / `streamFinished` delivery that occurs when the
frontend re-subscribes to a still-active stream (chat switches, tab remounts,
overlapping subscribes). Observed as doubled streaming text live in the UI while
persisted content stays correct.

Root causes (from investigation):

1. **Server**: every `streamSubscribe` adds a new forwarding task + subscriber
   sender; no `streamUnsubscribe` exists; connection cleanup and
   `unsubscribeChat` never touch `StreamManager`; forwarders ignore dead
   connections. N subscribes from one connection ⇒ every chunk delivered N times.
2. **Frontend**: `ChatStore.#startStreaming` has an unguarded `await` that can
   leak an `onStreamEvents` listener set (cleanup handle overwritten); the MobX
   reaction is keyed by message object identity (re-fires on harmless
   replacements); `#stopStreaming` is purely local.

## Design

### 1. Sequence numbers (per-stream, hardening)

- `StreamState` gains `seq: u64`, starting at 0, incremented on every `push`
  that produces a chunk. Each push produces exactly one chunk (plugin pushes one
  delta type per request), so chunk order == seq order.
- Subscriber notifications are wrapped in a new internal
  `StreamMessage { seq: u64, chunk: StreamChunk }` sent over the mpsc channel.
  `finish()` sends `StreamMessage { seq: <final seq>, chunk: Finished }`.
- `StreamSnapshot` and `StreamSubscribeResult` gain `seq` (the snapshot's current
  seq — clients seed their dedup cursor from it).
- `streamChunk` event payload gains `seq`; `streamFinished` gains the final `seq`.
- A new stream (after `finish` removes the entry) restarts at seq 0. Clients
  always re-subscribe before processing a new stream (fresh snapshot), so the
  cursor resets naturally — no cross-stream collision.
- Frontend drops any `streamChunk` with `seq <= lastSeenSeq` — duplicates become
  harmless even if some path still double-delivers.

### 2. Server: per-connection subscriber registry + real unsubscribe

- `StreamState.subscribers` becomes `Vec<Subscriber>` where
  `Subscriber { connection_id: String, sender: UnboundedSender<StreamMessage> }`.
- `subscribe_and_get(chat_id, connection_id)`:
  - removes any existing subscriber with the same `connection_id` first
    (dropping the old sender closes the old forwarder's channel ⇒ task exits),
  - then pushes the new subscriber and returns the snapshot.
  ⇒ repeat subscribes **replace** instead of duplicate.
- New `StreamManager::unsubscribe(chat_id, connection_id)` — removes the
  subscriber (sender dropped ⇒ forwarder exits).
- New `StreamManager::remove_connection(connection_id)` — removes the
  connection's subscriber entry from **all** streams. Called from
  `connection.rs` after `unregister_connection`.
- New protocol method `streamUnsubscribe` (`StreamUnsubscribeParams { chat_id }`
  / `StreamUnsubscribeResult {}`) routed like other stream methods.
- Forwarder hygiene: `SubscriptionManager::send_to_connection` returns `bool`
  (true = delivered); the stream forwarding task `break`s on `false` instead of
  spinning on a dead connection.
- `push()` retains subscribers whose channel send succeeds (unchanged logic,
  adapted to `Subscriber`).

```mermaid
sequenceDiagram
    participant F as Frontend
    participant S as Server
    participant M as StreamManager

    F->>S: streamSubscribe chatId
    S->>M: subscribe_and_get chatId connId
    Note over M: drop existing subscriber for connId<br/>old forwarder channel closes
    M-->>S: snapshot + seq
    S-->>F: result with seq
    Note over S: spawn forwarder task
    S->>F: streamChunk seq 1
    S->>F: streamChunk seq 2
    F->>S: streamUnsubscribe chatId
    S->>M: unsubscribe chatId connId
    Note over M: sender dropped, forwarder exits
    F->>S: streamSubscribe chatId again later
    Note over F: cursor seeded from snapshot seq,<br/>chunks with seq less or equal are dropped
```

### 3. Frontend: race-free streaming lifecycle

In `ChatStore`:

- **Reaction keyed by streaming chat id**:
  `reaction(() => this.streamingMessage?.chatId ?? null, ...)` — fires when the
  *streaming chat* changes, not when message objects are replaced by
  `messageAdded`/`messageUpdated`/`selectChat`.
- **Generation guard in `#startStreaming`**: private `#streamGeneration: number`
  bumped at entry of `#startStreaming` and in `#stopStreaming`. Capture the value
  before `await streamSubscribe(...)`; after the await, if the generation is
  stale, return without applying the snapshot or registering listeners (no
  leaked listener sets, no overwritten cleanup handles).
- **Server unsubscribe on stop**: track `#streamChatId`; `#stopStreaming` calls
  `streamUnsubscribe(chatId)` fire-and-forget (best effort, catch + warn).
- **Seq dedup**: `#lastStreamSeq: number` (non-observable private field) seeded
  from the subscribe result; `#handleStreamChunk` early-returns on
  `data.seq <= #lastStreamSeq`, otherwise updates the cursor and applies.

### 4. `rhd_chat_client` parity

Add `stream_unsubscribe(&self, params: StreamUnsubscribeParams)` request method
next to `stream_subscribe`. `ChatEvent::StreamChunk` payloads gain `seq`
automatically via the API types; no dispatch changes.

## File Changes

### `packages/rhd_chat_api`
- `src/methods/stream_unsubscribe.rs` — NEW: params/result types + serde tests.
- `src/methods/mod.rs` — register `stream_unsubscribe`.
- `src/methods/stream_subscribe.rs` — add `seq: u64` to `StreamSubscribeResult` + test.
- `src/events/stream_chunk.rs` — add `seq: u64` to `StreamChunkData` + test.
- `src/events/stream_finished.rs` — add `seq: u64` to `StreamFinishedData` + test.

### `packages/rhd_chat_server`
- `src/streams.rs` — `Subscriber` struct, `StreamMessage` wrapper, `seq` counter,
  `subscribe_and_get(chat_id, connection_id)` replace semantics,
  `unsubscribe`, `remove_connection`, updated unit tests. If the file exceeds
  the size limit, extract tests to `src/streams/tests.rs` (pattern:
  `rhd_plugin_sub_chat/src/recovery/tests.rs`).
- `src/handlers/stream.rs` — pass `connection_id` into `subscribe_and_get`;
  forwarder uses `StreamMessage`, builds `seq` into event payloads, breaks when
  `send_to_connection` returns false; NEW `stream_unsubscribe` handler.
- `src/handlers/mod.rs` — route `"streamUnsubscribe"`.
- `src/connection.rs` — after `unregister_connection`, call
  `stream_manager.remove_connection(&connection_id).await`.
- `src/subscriptions.rs` — `send_to_connection` returns `bool`.
- `tests/websocket_tests.rs` — e2e: duplicate subscribe delivers each chunk once
  with strictly increasing seq; `streamUnsubscribe` stops delivery; two
  connections each get one copy; disconnect cleanup.

### `packages/rhd_chat_client`
- `src/client.rs` — `stream_unsubscribe` method.

### `frontend`
- `src/lib/api/schemas.ts` — `seq: z.number()` in `StreamChunkDataSchema`,
  `StreamFinishedDataSchema`, `StreamSubscribeResultSchema`.
- `src/lib/api/chatApiImpl.ts` — NEW `streamUnsubscribe(chatId)`; export.
- `src/stores/ChatStore.ts` — generation guard, chatId-keyed reaction,
  `#lastStreamSeq` dedup, `#streamChatId` + unsubscribe on stop.
- `src/stores/ChatStore.test.ts` — tests: stale-generation start registers no
  listeners; duplicate seq chunks dropped; message-object replacement does not
  re-subscribe; stop calls `streamUnsubscribe`.

### `memory`
- `protocols.md` — `streamUnsubscribe` method; `seq` on stream events/results.
- `architecture.md` — StreamManager: subscriber registry, replace semantics,
  remove_connection, seq counter.
- `features/chat.md` — streaming section: at-most-once chunk delivery
  guarantees (server dedup + client seq gating).

## Implementation Order

1. API crate types (seq + streamUnsubscribe) — foundation for everything else.
2. Server StreamManager rework + unit tests.
3. Server handlers/routing/connection cleanup + websocket e2e tests.
4. `rhd_chat_client` parity method.
5. Frontend schemas + API function.
6. Frontend ChatStore lifecycle rework.
7. Frontend tests.
8. Memory docs.
9. Full validation.

## Risks & Mitigations

- **Behavior change: repeat `streamSubscribe` now replaces the forwarder.**
  The Rust client (`ChatEvent::StreamChunk` dispatch) and any future consumer
  that intentionally subscribes twice per connection would see one copy instead
  of two — that is the point; in-tree consumers subscribe at most once per chat.
- **Seq reset across streams**: safe because clients always re-subscribe when a
  new streaming message appears (reaction) and seed the cursor from the
  snapshot; snapshot-after-finish returns a fresh empty state (existing
  behavior preserved).
- **`send_to_connection` signature change** (`() -> bool`): all existing call
  sites ignore the return value — compiles unchanged; only the stream forwarder
  acts on it.
- **Frontend stale-abort timing**: a subscribe that resolves after stop must not
  resurrect streaming state; the generation guard covers both state application
  and listener registration.
- **File size limits**: `streams.rs` (431 lines) and `ChatStore.test.ts` will
  grow — extract test modules per the code-splitting conventions if they exceed
  the limit.

## Success Criteria

- WebSocket e2e: subscribing twice for the same chat on one connection yields
  exactly one copy of each `streamChunk`, with strictly increasing `seq`.
- After `streamUnsubscribe`, no further `streamChunk`/`streamFinished` events
  reach that connection for the chat.
- Client disconnect removes stream subscribers server-side (no leaked
  forwarders; unit-testable via `remove_connection`).
- Frontend unit tests: overlapping `#startStreaming` calls register exactly one
  listener set; duplicate-seq chunks are dropped; `messageUpdated` on the
  streaming message does not re-subscribe; leaving a chat calls
  `streamUnsubscribe`.
- Manual scenario (original bug): start a sub-chat, switch chats/tabs mid-stream
  and back — streaming text renders once, no duplicates after refresh either.
- `mise run test-cargo`, `mise run check-cargo`, `npm --prefix frontend run test`
  and `npm --prefix frontend run check` all pass.

## Validation Commands

```bash
mise run test-cargo
mise run check-cargo
npm --prefix frontend run test
npm --prefix frontend run check
```
