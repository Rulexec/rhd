# AI Proxy Logging Storage (Schema v5)

Reference for reading or decoding `chats.sqlite3` produced by `rhd_ai_proxy` (`PRAGMA user_version = 5`, `PRAGMA auto_vacuum = INCREMENTAL`).

Source of truth in code:
- Rust writer & migrator: `packages/rhd_ai_proxy/src/logging/{schema,blobs,spans,db,messages,decisions,prune,migrate}.rs`
- Node reader: `frontend-proxy/src/server/{db,codec,queries}.ts`

---

## Tables Overview

| Table | Purpose |
|---|---|
| `blobs` | Shared content-addressed pool (`id`, `hash` = 32-byte `blake3` of uncompressed bytes, `codec`, `data`). Stores completions `messages[i]`, `tools`, assembled assistant replies, and Decisions `state` & `questions`. |
| `chats` | Chat metadata (`id`, `title`, `model`, `created_at`, `updated_at`). |
| `prefix_hashes` | Rolling message-prefix `blake3` chain (`hash`, `chat_id`, `len`) for chat classification. |
| `requests` | Completions request metadata (`id`, `chat_id`, `ts`, `method`, `path`, `model`, `stream`, `status`, `duration_ms`, `error`, `response_assembled_blob_id`, `response_model`, `usage`, `response_meta`). |
| `raw` | Completions bodies (`request_id`, `request_codec`, `request_template`, `response_codec`, `response_body`, `response_pruned`). |
| `messages` | Normalized chat turns (`id`, `chat_id`, `seq`, `role`, `canonical_hash`, `blob_id`, `tool_call_id`, `name`, `source`, `request_id`). Shares `blobs` with `raw` and `requests.response_assembled_blob_id`. |
| `decision_requests` | Decisions metadata (`id`, `ts`, `path`, `model`, `status`, `duration_ms`, `error`, `provider`, `attempts`, `state_blob_id`, `questions_blob_id`, `answers`, `response_model`, `usage`). |
| `decision_raw` | Decisions bodies (`decision_id`, `request_codec`, `request_template`, `response_codec`, `response_body`). |

---

## Codec Tags (`codec`, `request_codec`, `response_codec`)

| Value | Encoding | How to decode |
|---|---|---|
| `0` | Raw uncompressed bytes | Use `data` verbatim |
| `1` | Standard `zstd` frame | Decompress with zstd (`zstd::stream::decode_all` in Rust, `node:zlib.zstdDecompressSync` in Node ≥ 22.15, `zstandard.ZstdDecompressor().decompress` in Python) |

Compression is applied whenever `zstd(raw).len() < raw.len()`; otherwise `codec = 0`.

---

## Binary Request Template Framing (`raw.request_template`, `decision_raw.request_template`)

First decompress `request_template` according to `request_codec` to obtain `framed: bytes`. Then inspect `framed[0]`:

### Tag `0x00` — Raw fallback
```
[0x00][raw_bytes...]
```
Original HTTP request bytes are `framed[1..]`. Used for non-JSON / non-UTF8 bodies or objects without extractable spans.

### Tag `0x01` — Byte-exact span template
All integers are **little-endian**.
```
[0x01]
[u32_le span_count]
repeat span_count times:
    [u32_le lit_len]
    [lit_len bytes: literal slice]
    [i64_le blob_id]              -- foreign key to blobs.id
[u32_le tail_len]
[tail_len bytes: trailing literal slice]
```

**Reconstruction algorithm:**
1. Parse `span_count`, the `span_count` `(lit_i, blob_id_i)` pairs, and `tail`.
2. Batch-fetch referenced rows from `SELECT id, codec, data FROM blobs WHERE id IN (...)` and decompress each according to `codec`.
3. Concatenate `lit_0 + blob[id_0] + lit_1 + blob[id_1] + ... + tail`.
4. Result is **byte-for-byte identical** to the original HTTP request body received by the proxy.

Spans extracted on write:
- Completions (`raw`): each element of top-level `"messages": [...]` and top-level `"tools": [...]`.
- Decisions (`decision_raw`): top-level non-null `"state"` and `"questions"`.

---

## Reading Each Entity

- **Conversation turns (`messages`):**
  1. `SELECT m.seq, m.role, m.tool_call_id, m.name, m.source, m.request_id, b.codec, b.data FROM messages m JOIN blobs b ON b.id = m.blob_id WHERE m.chat_id = ? ORDER BY m.seq ASC`.
  2. Decompress `b.data` → UTF-8 JSON object (`content`, `tool_calls`, `reasoning_content`, `reasoning`, `reasoning_details`, etc.).
- **Completions request detail (`requests` + `raw`):**
  1. Reconstruct `request_body` from `(raw.request_codec, raw.request_template)` via template framing above.
  2. `response_body`: if `raw.response_body IS NOT NULL`, decompress using `raw.response_codec`. If `NULL` and `raw.response_pruned = 1`, raw SSE was pruned after 24 hours; if `NULL` and `response_pruned = 0`, the request is in flight.
  3. `response_assembled`: if `requests.response_assembled_blob_id IS NOT NULL`, fetch and decompress from `blobs`. Contains assembled message JSON (`role`, `content`, `refusal`, `tool_calls`, `reasoning_content`, `reasoning`, `reasoning_details`, `finish_reason`).
  4. `requests.response_model` (TEXT), `requests.usage` (JSON TEXT — includes `prompt_tokens_details.cached_tokens`, `completion_tokens_details`, `cost`, `cost_details`, etc.), and `requests.response_meta` (JSON TEXT — all other top-level keys like `id`, `created`, `object`, `provider`, `service_tier`, plus nested `choice` keys like `finish_reason`, `native_finish_reason`, `logprobs`) are plain SQLite TEXT columns — readable directly with `sqlite3` / `json_extract`.
- **Decisions list & detail (`decision_requests` + `decision_raw`):**
  1. Decompress `state_blob_id` and `questions_blob_id` from `blobs` (UTF-8 JSON; cache by `blob_id` per page since `questions` repeats heavily). `answers`, `response_model`, and `usage` are plain TEXT.
  2. Reconstruct raw request from `decision_raw.(request_codec, request_template)` and decompress `decision_raw.(response_codec, response_body)`.

---

## SSE Retention & Migration

- **24-hour SSE pruning:** While running with `proxy.logging`, `rhd_ai_proxy` spawns a background task that runs on startup and every **5 hours**. It clears `raw.response_body = NULL`, `response_codec = NULL`, `response_pruned = 1` for streaming completions (`requests.stream = 1`) where `requests.ts < now - 24h` (regardless of status/error), then runs `PRAGMA incremental_vacuum`. Non-streaming completions (`stream = 0`) and Decisions replies are never pruned.
- **Offline migration (v2/v3/v4 → v5):** Stop `rhd_ai_proxy` and run:
  ```sh
  rhd_ai_proxy migrate <logging-dir-or-sqlite-file>
  ```
  Streams sequentially into `<db>.migrating`, backfills missing `response_model` / `usage` / `response_meta` and reasoning fields from stored raw responses before applying 24-hour SSE pruning, verifies row counts, and atomically replaces the database file in place (no backup file kept).
