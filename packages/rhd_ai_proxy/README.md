# rhd_ai_proxy

A small utility binary (not part of the core product): an OpenAI-compatible reverse proxy that
forwards requests to a target provider and injects per-model `extraBody` fields into completion
requests. Streaming (SSE) responses are piped through unchanged. Optional limits cap the request
rate and the number of concurrent requests — the excess is queued — with a reactive backoff when
the provider answers `429`. An optional `logging` section records every completions chat — and, with
the Decisions endpoint on, every Decisions request — into a SQLite database for inspection and
debugging.

## What it does

1. Listens on `proxy.port` (bound to `127.0.0.1`).
2. For every incoming request:
    - Strips a leading `/v1` from the path and appends the remainder to `proxy.target.path`
      (so `http://localhost:1234/v1/chat/completions` → `https://example.org/raw/openrouter/v1/chat/completions`).
    - Forwards all headers except `host`, `content-length`, and hop-by-hop headers
      (`connection`, `keep-alive`, `proxy-connection`, `te`, `trailer`, `transfer-encoding`, `upgrade`).
      The `Host` header is derived from the target URL automatically.
    - When `proxy.target.apiKey` is configured, an `Authorization: Bearer <token>` header is
      sent to the target on every request, replacing any `Authorization` header supplied by
      the client. When no `apiKey` is configured, the client's `Authorization` header is
      forwarded unchanged.
    - When `proxy.maxConcurrentRequests` or `proxy.rateLimit` is configured, the request first
      waits in a FIFO queue for a free slot before it is sent upstream (see
      [Rate limiting, concurrency cap & 429 backoff](#rate-limiting-concurrency-cap--429-backoff)).
    - If the path is a completions endpoint (`/chat/completions` or `/completions`), the body is a
      JSON object, and its `model` matches a key in `proxy.models`, the model's `extraBody` keys are
      merged into the **top level** of the request body.
    - When `proxy.logging` is configured, completions requests are recorded into a SQLite
      database (see [Chat logging](#chat-logging)), and so is every request served by the
      Decisions endpoint (see [Decisions requests](#decisions-requests)).
    - When `proxy.decisions` is configured, `POST` on each of its paths is served by the Decisions
      endpoint instead, with provider fallback (see [Decisions endpoint](#decisions-endpoint)).
3. Pipes the upstream response (status, headers, raw byte stream) back to the client, so SSE
    streaming works with no buffering. Upstream connection failures produce `502 Bad Gateway`;
    with `proxy.retry` configured, completions requests that get no response headers in time are
    aborted and transparently retried (see [Upstream timeout & retry](#upstream-timeout--retry));
    with `proxy.rateLimit` configured, an upstream `429` triggers a backoff and a transparent
    resend (see [Rate limiting, concurrency cap & 429 backoff](#rate-limiting-concurrency-cap--429-backoff)).

## Configuration

```yaml
proxy:
  port: 1234
  target:
    path: https://example.org/raw/openrouter/v1
    # Optional: sent as `Authorization: Bearer <token>` on every forwarded request.
    # Accepts a literal string or `{ env: "VAR_NAME" }` to read from the environment.
    apiKey: sk-example-token
  models:
    "z-ai/glm-5.3":
      extraBody:
        provider:
          sort: throughput
          max_price: {"prompt": 1, "completion": 2}
  # Optional: abort + transparently retry completions requests when the
  # provider sends no response headers within responseTimeoutSecs.
  retry:
    responseTimeoutSecs: 120
    maxAttempts: 3
    # Append a "Continue" user message to timeout-retry bodies so each retry
    # is byte-distinct (identical resends were observed to stall again).
    # Default true; false restores byte-identical resends.
    continueOnRetry: true
  # Optional: at most 5 requests in flight to the target at once; further
  # requests wait in a FIFO queue for a free slot.
  maxConcurrentRequests: 5
  # Optional: at most 10 upstream requests within any 1-second window; further
  # requests wait in a FIFO queue. Also enables the reactive 429 backoff.
  rateLimit:
    requests: 10
    perSeconds: 1
  # Optional: record every completions chat, and every Decisions request, into a
  # SQLite database.
  logging:
    path: ./proxy-logs
  # Optional: a POST endpoint for Decisions-shaped requests, served by a
  # prioritized list of providers with fallback.
  decisions:
    paths: [/decisions]
    anyModel: any
    responseTimeoutSecs: 10
    providers:
      - name: first
        model: example/decisions-small
        path: /raw/example/decisions
      - name: second
        model: example/decisions-large
        path: https://decisions.example.org/api/decisions
```

- Parsing is strict: unknown fields are rejected, and keys are camelCase (`extraBody`, `apiKey`).
- `target.path` must be an absolute `http(s)` URL.
- `target.apiKey` is optional. When set, it overrides any client-supplied `Authorization` header.
- `models` is optional; model keys are matched exactly against the request body's `model` field.
- `retry` is optional and disabled when omitted. `responseTimeoutSecs` must be ≥ 1;
  `maxAttempts` (total attempts, `1` = no retry) defaults to `3`; `continueOnRetry` defaults
  to `true` (see [Upstream timeout & retry](#upstream-timeout--retry)).
- `maxConcurrentRequests` is optional; when omitted there is no cap. It must be ≥ 1.
- `rateLimit` is optional and disabled when omitted. `requests` and `perSeconds` must both be
  ≥ 1 (see [Rate limiting, concurrency cap & 429 backoff](#rate-limiting-concurrency-cap--429-backoff)).
- `logging.path` is a folder for the database file (`chats.sqlite3`); relative paths are resolved
  against the config file location. The folder is created when missing. Omit the section to
  disable logging entirely.
- `decisions` is optional and disabled when omitted. `paths` (default `[/decisions]`) are the
  client-facing `POST` routes, `anyModel` (default `any`) the alias for the whole provider chain,
  `responseTimeoutSecs` (default `10`, ≥ 1) the bound of one attempt. `providers` needs at least
  one entry with a unique `name` and `model`: a `path` starting with `/` replaces the path of
  `target.path` (same origin), any other `path` must be an absolute http(s) URL; `apiKey` overrides
  `target.apiKey` for that provider and `unwrap` names the body key of a wrapped payload
  (see [Decisions endpoint](#decisions-endpoint)).

See [`proxy.example.yaml`](proxy.example.yaml).

## Body injection example

Incoming:

```json
{"model": "z-ai/glm-5.3", "messages": [{"role": "user", "content": "Hello"}]}
```

Forwarded to target:

```json
{"model": "z-ai/glm-5.3", "messages": [{"role": "user", "content": "Hello"}],
 "provider": {"sort": "throughput", "max_price": {"prompt": 1, "completion": 2}}}
```

## Upstream timeout & retry

With `proxy.retry` configured, the proxy bounds how long it waits for the provider to start
responding on completions endpoints, and retries transparently when that bound is exceeded —
the client sees a single clean exchange and never learns a retry happened (the request body is
buffered in the proxy, and nothing is sent to the client before upstream response headers
arrive).

| Upstream outcome | Retried? |
|---|---|
| No response headers within `responseTimeoutSecs` | yes — attempt aborted and resent |
| Transport error (connection refused / reset / TLS) | yes |
| HTTP response received (any status, incl. 429/5xx) | no — piped through unchanged¹ |

¹ With `proxy.rateLimit` configured, a `429` is additionally resent after a backoff — see
[Rate limiting, concurrency cap & 429 backoff](#rate-limiting-concurrency-cap--429-backoff).

Semantics:

- `maxAttempts` is the **total** attempt count (original + retries), default `3`. Worst-case
  client wait is `responseTimeoutSecs × maxAttempts`.
- Applies to completions paths only (`/chat/completions`, `/completions`); every other path
  (e.g. `GET /v1/models`) keeps the no-timeout behavior regardless of configuration.
- All attempts timing out → `504 Gateway Timeout` with the attempt count in the body; all
  attempts failing with transport errors → `502 Bad Gateway` (same as an unreachable upstream,
  plus the attempt count).
- Retries are immediate (no backoff). Each aborted attempt drops its upstream connection.
- Timeout retries carry a **"Continue" nudge** (`continueOnRetry`, default `true`): the resent
  body gets a trailing `{"role": "user", "content": "Continue"}` user message — `"Continue"` on
  the first retry, one extra trailing space per attempt beyond that — so every retry is
  byte-distinct (byte-identical resends were observed to stall again, consistent with
  hash-keyed routing or prompt caching upstream). The nudge is always derived from the
  original body (never stacked) and is skipped when the last message carries unanswered
  `tool_calls` (strict providers reject a user message there) or the body has no non-empty
  `messages` array (e.g. legacy `/completions` `prompt` bodies). Set `continueOnRetry: false`
  to restore byte-identical resends. Transport-error retries always resend verbatim — the
  provider never saw the body, so there is nothing to unstuck.
- Retries are invisible in the logging database: one request row per client request, with the
  final outcome (a timeout-exhausted exchange records the timeout in `error`) — and the nudge
  is never recorded either: `raw.request_body`, `messages`, and `prefix_hashes` always reflect
  the original client request. The per-retry `warn` lines and the `attempts` field in the
  exchange timing summary are visible via `tracing`.
- In the timing summary, `provider_ttfb_ms` measures the attempt that produced the response:
  from the request being fully uploaded (`upload_done`) to the first response byte — the pure
  "provider has my request, when does it answer?" number (connect/TLS/upload live in
  `upstream_upload_ms`). Time burned on aborted attempts accumulates in `retry_wasted_ms`, so
  the client-perceived wait ≈ pre-send phases + `concurrency_wait_ms` + `rate_limit_wait_ms` +
  `retry_wasted_ms` + `upstream_upload_ms` + `provider_ttfb_ms`.

## Rate limiting, concurrency cap & 429 backoff

Two optional limits keep the proxy inside the provider's quotas. Both are checked **before** an
upstream send: a request that would exceed a limit is not proxied right away — it waits in a FIFO
queue (arrival order; a retried request re-enters at the back) and goes out as soon as the limit
allows. The client only perceives the added latency.

```yaml
proxy:
  # At most 5 requests in flight to the target at once.
  maxConcurrentRequests: 5
  # At most 20 requests within any 10-second window.
  rateLimit:
    requests: 20
    perSeconds: 10
```

| Limit | What counts as one slot | When a slot frees |
|---|---|---|
| `maxConcurrentRequests` | a request in flight: from its upstream send until its response stream ends (a streaming response holds its slot until the last chunk) | when the response stream ends |
| `rateLimit` | an upstream send, by its start time, inside a sliding window of `perSeconds` seconds — bursty: an empty window admits `requests` sends at once | as its oldest send leaves the window |

Semantics:

- Both apply to **every** upstream send, whatever the path (`GET /v1/models` included), and
  retries included: each attempt takes fresh slots.
- A request takes its in-flight slot first and its rate-limit slot second, so the rate is accounted
  at the moment the request actually leaves the proxy — never while it is still queued. (Taking
  them the other way round would let requests released by the concurrency cap leave in a burst
  on stale rate slots.) A consequence to keep in mind when reading logs: requests waiting for a
  rate slot hold in-flight slots while they wait, so requests queued *behind* them report
  `concurrency limit reached` even though the root cause is the rate limit or a `429` cooldown —
  the `rate limit reached` / `upstream rate limited (429)` lines just before it tell the story.
- Both limits are process-local: several proxies in front of one provider each get their own budget.

An upstream `429` while `proxy.rateLimit` is configured is **not** piped through right away:

- The limiter pauses for a cooldown, which holds back every queued and retried request — the
  proxy's rate drops until the provider stops throttling.
- The cooldown starts at 1 s and doubles with every consecutive `429` (2 s, 4 s, …), capped at
  30 s. The response's `retry-after` hint is honoured as a lower bound under the same cap
  (delta-seconds; `1.5s` and `1500ms` are accepted, HTTP-dates are ignored). Any other upstream
  response ends the streak, so the next `429` starts over at 1 s.
- The throttled request itself is resent **verbatim** after the cooldown (no "Continue" nudge — the
  provider never processed it), at most 2 times per client request. The third `429` is passed
  through to the client unchanged, status and body.
- These resends have their own budget and do not count against `retry.maxAttempts`.
- Without `rateLimit`, a `429` is piped through at once like any other upstream status.

Queueing and backoff are invisible in the logging database (one request row per client request,
with the final outcome); they show up in `tracing` and in the timing summary
(`concurrency_wait_ms`, `rate_limit_wait_ms`; a `429` round trip plus its cooldown lands in
`retry_wasted_ms`).

## Decisions endpoint

With `proxy.decisions` configured, the proxy also serves **Decisions**-shaped requests: the client
sends `model`, `state` and typed `questions` and gets back one JSON document with typed `answers`
and their probabilities — no `messages`, no streaming. With `proxy.logging` on, each request is also
recorded in the logging database, one row per request (see [Decisions requests](#decisions-requests)).
`POST` on each `decisions.paths` entry (default `/decisions`) is routed there; other methods on those
paths get `405`; everything else, `/v1/chat/completions` included, still goes through the catch-all.
Only the top-level `model` is rewritten for the upstream — every other field (`session_id`, `user`,
`assets`, …) is passed on as sent.

| Request `model` | Providers tried, in order |
|---|---|
| `anyModel` (default `any`) | every provider in `decisions.providers` order; the first valid answer wins |
| a model listed by a provider | that provider only — one attempt, no fallback |
| anything else | `404` from the proxy, no upstream request; the message lists the known models |

A **valid answer** is a `2xx` whose (unwrapped) body is a JSON object with an `answers` object.
Each provider gets exactly one attempt — there is no retry on the same provider and no cooldown
after a failure — and every attempt takes slots from the shared concurrency cap and rate limiter
like any upstream send (`429` backoff included). When the chain is exhausted:

| Last outcome of the chain | Response |
|---|---|
| the last upstream `4xx` seen, at any position | that `4xx` — it outranks a later `5xx` or timeout |
| an upstream `5xx` | that status |
| `2xx` without an `answers` object | `502` |
| no response within `responseTimeoutSecs` | `504` |
| transport error (unreachable, reset) | `502` |

- **A fallback changes the answering model.** Providers score differently, so probabilities are not
  comparable across fallbacks: pin a model when the numbers matter, and read `x-ai-proxy-provider`
  when using `any`. A failing first provider costs every `any` request its failure latency, up to
  the full timeout, until it recovers — visible as `decisions attempt failed` warnings.
- **Response.** The answer is passed through as one JSON document (key order and number formatting
  may differ from the upstream bytes); with `unwrap` set, the body key it names takes the body's
  place first. A missing `id` is generated (`dec-…`) and a missing `provider` set to the provider's
  `name`; `model`, `answers` and `usage` are never touched. `x-ai-proxy-provider` names the
  provider that answered and `x-ai-proxy-attempts` counts the providers tried (`0` for a rejected
  request).
- **Errors** are `{"error": {"code": <status>, "message": <text>}}`. An upstream error body that
  already has an `error` key is passed unchanged; any other body (plain text included) is wrapped
  as `error.upstream` next to the status code and its canonical reason.
- **Limits.** An attempt waits at most `responseTimeoutSecs` for the response headers and once more
  for the body, so a request can take up to `2 × responseTimeoutSecs × providers` plus queueing; an
  upstream body is capped at 8 MiB. Since the answer is parsed, a client's `accept-encoding` is not
  forwarded: the provider is asked for an uncompressed body.

## Usage

```sh
cargo run -p rhd_ai_proxy -- --config packages/rhd_ai_proxy/proxy.example.yaml
```

Point any OpenAI-compatible client at `http://127.0.0.1:1234/v1`. For example, in `rhd.yaml`
model config use `baseUrl: http://127.0.0.1:1234/v1`.

```sh
curl -N http://127.0.0.1:1234/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"model": "z-ai/glm-5.3", "messages": [{"role": "user", "content": "Hello"}], "stream": true}'
```

## Chat logging

With `proxy.logging` configured, the proxy records every completions request (any request whose
body is a JSON object with a non-empty `messages` array) into `chats.sqlite3` inside the given
folder. The goal is debugging: see which chats passed through and exactly what the harness sent
and received. Requests served by the Decisions endpoint are logged as well, one row per request in
`decision_requests` (see [Decisions requests](#decisions-requests)). Other traffic (e.g.
`GET /v1/models`, embeddings) is not logged.

### Chat identity

The OpenAI-compatible API is stateless — requests carry no chat identifier, only the full
`messages` history. Chats are therefore identified by content: every request computes a rolling
hash chain over its messages (`h_i = blake3(h_{i-1} || message_i)`), and the chain is classified
against each chat's **frontier** — the longest history that chat has ever registered:

| Incoming history | Classification |
|------------------|----------------|
| identical to any registered history | **retry** — same chat |
| extends a chat's frontier (append-only) | **continuation** — same chat |
| forks from an earlier point of a chat (subset, sub-chat, edited/regenerated resend) | **branch** — a new, independent chat row |
| shares no prefix with any chat | **new chat** |

Each prefix hash has a single owner (first registrant) and is never re-pointed, so chats cannot
steal each other's identity. Branches intentionally have **no lineage columns** — the
parent/child relationship remains derivable from `prefix_hashes` if ever needed.

Content-only identification has inherent limits:

- Two clients extending byte-identical histories concurrently are indistinguishable — the first
  extension claims the chat, the later diverger becomes a branch.
- A sub-chat's seed request that exactly matches its parent's registered history is attributed
  to the parent as a retry; all of the sub-chat's subsequent traffic lands in its own branched
  chat.
- A harness that **mutates earlier messages mid-chat** (e.g. rewrites the system prompt with
  changing context) breaks the chain and forks a new chat.

### Schema

Schema version 4 (stamped in `PRAGMA user_version`). A database stamped with an older version is
**upgraded in place** when the proxy opens it: the schema is re-applied, the columns a re-applied
DDL cannot add to an existing table are added with `ALTER TABLE … ADD COLUMN`, and the new version
stamped. The DDL is safe to re-apply because every statement is `CREATE … IF NOT EXISTS` — existing
tables are left alone and only what is missing is created (version 3 added `decision_requests`;
version 2 had introduced `prefix_hashes.len` and `messages`). Version 4 is the first to extend
existing tables: it added `response_model` and `usage` to `requests` and `decision_requests`
(nullable, no default — existing rows read `NULL`). Upgrades are additive only; nothing existing is
ever altered. Two kinds of database are still rejected at startup: an unversioned file from before
versioning (v1), which must be deleted or moved to start fresh, and a database written by a newer
`rhd_ai_proxy`, which needs that newer build — do not delete it.

Both rejections surface as `Error: Logging(IncompatibleSchema { path, found, expected })`, so the
direction is the two versions: `found: 0` is an unversioned file, `found` above `expected` a newer
database, `found` between 1 and 3 is upgraded instead.

| Table | Contents |
|-------|----------|
| `chats` | `id`, `title` (first user message, truncated to 100 chars), `model`, `created_at`, `updated_at` |
| `prefix_hashes` | `hash` → `chat_id`, `len` (message count the hash covers); a chat's frontier is its `MAX(len)` row |
| `requests` | one row per logged request: `chat_id`, `ts`, `method`, `path`, `model`, `stream`, `status`, `duration_ms`, `error`, `response_assembled`, `response_model`, `usage` |
| `raw` | `request_body` (original bytes **before** `extraBody` injection) and `response_body` (full raw response; for streaming, the concatenated SSE bytes) |
| `messages` | normalized per-chat conversation, one row per message: `seq`, `role`, `message_json` (full canonical message), `content`, `tool_calls`, `tool_call_id`, `name`, `source` (`history`/`response`), `request_id` |
| `decision_requests` | one row per request served by the Decisions endpoint: `ts`, `path`, `model`, `status`, `duration_ms`, `error`, `provider`, `attempts`, `state`, `questions`, `answers`, `response_model`, `usage`, `request_body`, `response_body` |

`response_assembled` holds the assistant message reconstructed from the exchange: parsed SSE
deltas (content, tool calls, finish reason) for streams, or `choices[0].message` for JSON
responses. `NULL` when the response could not be parsed.

`model` is what the client asked for; `response_model` is what the reply says served it — a dated
version, or the model a router picked — and `usage` is the reply's `usage` object as JSON text
(token counts, and `cost` where the upstream reports one: OpenRouter adds the credits it charged).
Both are read from the reply only — for streams out of the chunks, `usage` being the one of the
last chunk that carries it, before `[DONE]` — and are `NULL` when the reply has neither (a failed
exchange, an error body). **The proxy never asks for them**: it adds no `usage` or
`stream_options` to a request. What a reply carries is the upstream's call — OpenRouter includes
usage in every reply, streams included (its `usage: {include: true}` and
`stream_options.include_usage` are deprecated no-ops); an upstream that follows OpenAI's convention
sends it on a stream only when the client set `stream_options.include_usage`.

The `messages` table mirrors each chat's conversation. Request histories are diff-appended in
first-seen order (this is how tool **results** — `role=tool` messages — are captured, since they
only ever appear inside subsequent histories); assembled responses append the assistant turn at
its own sequence position. The request history is authoritative: when a resent history disagrees
with stored rows, everything from the divergence point is replaced. `message_json` stores the
canonical message with top-level `finish_reason` stripped (so SSE-assembled and history-delivered
forms of the same turn compare equal); the other columns are extracted projections — `tool_calls`
as a JSON array on assistant turns, `tool_call_id` on tool-result turns — so the tool pipeline is
queryable without parsing raw bodies.

`status` is `NULL` while a response is still in flight; `error` is set when the proxy itself
failed to complete the exchange (e.g. upstream unreachable). If the client disconnects
mid-stream, the exchange is recorded with the bytes received so far.

### Inspecting

Use any SQLite client, e.g. `sqlite3 proxy-logs/chats.sqlite3`:

```sql
-- List chats, most recently active first
SELECT id, title, model, updated_at FROM chats ORDER BY updated_at DESC;

-- All requests of one chat, newest last
SELECT id, ts, model, stream, status, duration_ms, error
FROM requests WHERE chat_id = 42 ORDER BY id;

-- The chat's conversation with tool calls and results
SELECT seq, role, content, tool_calls, tool_call_id, source
FROM messages WHERE chat_id = 42 ORDER BY seq;

-- Assistant tool calls with their results, joined
SELECT a.seq, json_extract(c.value, '$.function.name') AS tool,
       json_extract(c.value, '$.function.arguments') AS arguments,
       t.content AS result
FROM messages a,
     json_each(a.tool_calls) c
LEFT JOIN messages t ON t.chat_id = a.chat_id AND t.tool_call_id = json_extract(c.value, '$.id')
WHERE a.chat_id = 42 AND a.tool_calls IS NOT NULL
ORDER BY a.seq, c.key;

-- What the harness sent in the latest exchange of a chat (raw JSON)
SELECT request_body FROM raw
WHERE request_id = (SELECT MAX(id) FROM requests WHERE chat_id = 42);

-- Every raw request body of a chat, in order (each carries the full history)
SELECT r.id, r.ts, raw.request_body
FROM requests r JOIN raw ON raw.request_id = r.id
WHERE r.chat_id = 42 ORDER BY r.id;

-- The assembled assistant replies of a chat
SELECT id, response_assembled FROM requests
WHERE chat_id = 42 AND response_assembled IS NOT NULL ORDER BY id;

-- What served each request and what it cost (NULL without a reported usage)
SELECT id, model, response_model,
       json_extract(usage, '$.prompt_tokens') AS prompt_tokens,
       json_extract(usage, '$.completion_tokens') AS completion_tokens,
       json_extract(usage, '$.cost') AS cost_usd
FROM requests WHERE chat_id = 42 ORDER BY id;

-- Cost of every chat, summed from the replies' reported usage
SELECT chat_id, COUNT(*) AS requests, SUM(json_extract(usage, '$.cost')) AS cost_usd
FROM requests GROUP BY chat_id ORDER BY cost_usd DESC;

-- The raw streamed bytes of one exchange
SELECT response_body FROM raw WHERE request_id = 7;

-- Requests that never completed (proxy stopped or upstream failed)
SELECT * FROM requests WHERE status IS NULL OR error IS NOT NULL;
```

### Decisions requests

With `proxy.logging` and `proxy.decisions` both configured, every `POST` on a decisions path leaves
one row in `decision_requests`. The row is inserted as soon as the request body has been read —
before validation and forwarding — and completed with the reply when the response is returned, so
no request that reached the proxy is lost:

- **Logged once the body is readable:** successes, a provider chain that ran out of answers, and
  requests the proxy rejects itself (`400` invalid body, `404` unknown model — with `attempts` `0`).
  A body that cannot be read (over the size limit, broken stream) leaves no row.
- **In flight:** `status` is `NULL` from arrival until the reply. A row with `status IS NULL` is a
  request being served — or one whose reply was never written because the proxy stopped.
- **One row per request, not per attempt:** `provider` names the provider that answered (`NULL`
  when none did) and `attempts` counts the providers tried. The outcome of a single attempt is not
  stored; the `decisions attempt failed` log lines have it.
- **Projections:** `state` and `questions` are the request's fields as compact JSON text (`NULL`
  when absent or `null`, kept in whatever shape they came); `answers` is the reply's `answers`
  object and `error` its `error.message` on a failed reply.
- **Reply metadata:** `response_model` is the `model` the reply names — the model that actually
  served an `anyModel` request, where `model` is only the alias — and `usage` the reply's `usage`
  object (`input_tokens`, `output_tokens` and the `cost` in credits that OpenRouter charges). Both
  are `NULL` on a failed reply.
- **Raw bodies:** `request_body` is the request exactly as received, `response_body` the JSON reply
  exactly as sent. `duration_ms` covers the whole exchange, arrival to reply.

The two commits per request (arrival and reply) share the completions database and its rules: both
are awaited before the response is returned, and both are best-effort — a database failure is a
`tracing` warning and never affects the response.

```sql
-- The latest decisions requests, newest first: the alias asked, the model that answered, the cost
SELECT id, ts, model, response_model, status, provider, attempts, duration_ms, error,
       json_extract(usage, '$.cost') AS cost_usd, answers
FROM decision_requests ORDER BY id DESC LIMIT 20;
```

There is a small web viewer: [`frontend-proxy`](../../frontend-proxy/README.md).

Notes:

- Every request stores its full raw body, so a chat with *N* turns costs O(N²) storage —
  fine for a debug tool; delete the database file to reset.
- Logging is best-effort: database failures are logged via `tracing` and never affect proxied
  requests.
- Classification, hash registration, request insertion, and history diffing happen in one
  transaction per request, so interleaved requests from parallel chats cannot misattribute.
- The logging database is fully independent of the main `rhd_db` chat storage.
- Multiple proxy processes may share one `logging.path`: connections use WAL with a busy
  timeout, so concurrent writers queue instead of failing, and chat grouping is shared across
  the proxies. Caveat: if two proxies receive the first message of the same new chat at the
  same instant, each may create its own chat row. The database must be on a local filesystem —
  WAL does not work over network mounts.

## Logging

Per request (via `tracing`, level controlled by `RUST_LOG`, default `info`):

- `incoming request` — method and path.
- `applied model extraBody override` — model name and target URL, when an override was merged
  (`debug`-level `no extraBody override applied` otherwise).
- `upstream response timeout, retrying` / `upstream request failed, retrying` (warn) — per
  aborted retry attempt, when `proxy.retry` is configured.
- `appended continue nudge to retry attempt` (debug) — when a timeout-retry body was modified
  with the "Continue" nudge (message content is never logged).
- `rate limit reached, request queued` / `concurrency limit reached, request queued` (info) —
  attempt and `queued_ms`, when a send waited at least 50 ms for a slot (shorter waits appear
  only in the timing summary's `rate_limit_wait_ms` / `concurrency_wait_ms`).
- `upstream rate limited (429), backing off before retry` (warn) — attempt, resend count, the
  applied `backoff_ms` and the upstream `retry_after_ms` hint, if any; once the resends are spent,
  `upstream rate limited (429), retry budget exhausted; passing the response through` (warn).
- `upstream responded` — upstream status code, `ttfb_ms`, and attempt count;
  `upstream exchange failed` (error) on terminal timeout/transport failure.
- `decisions request` — model, mode (`any` or `specific`) and the provider chain;
  `decisions request served` — the answering provider, attempts and `elapsed_ms`;
  `decisions request failed` (warn) — provider, status, attempts and `elapsed_ms` of a request no
  provider answered; `decisions request rejected` (warn) — status and reason of a `400`/`404`
  before any attempt. Bodies are never logged.
- `decisions attempt failed` (warn) — provider, outcome (`http <status>`, `invalid`, `timeout`,
  `transport`) and the attempt's own `elapsed_ms`.
- `chat logging enabled` — database path, when `proxy.logging` is configured.
- `rate limit enabled` / `concurrency limit enabled` — the configured limits at startup;
  `decisions endpoint enabled` — its routes and provider count, when `proxy.decisions` is configured.

## Development

```sh
cargo test -p rhd_ai_proxy
```

Integration tests run the proxy against local echo/SSE upstreams and cover path mapping, `Host`
rewrite, `extraBody` injection, header passthrough, query preservation, incremental SSE streaming,
error passthrough, `502` on unreachable upstream, and the timeout/retry mechanism (timeout
retries carrying the Continue nudge with per-attempt suffixes, the `tool_calls`/prompt-body
guards, opt-out byte-identical resends via `continueOnRetry: false`, nudges never appearing in
the logging database, `504` on exhaustion, transport-error retries, completions-only gating,
and the disabled-by-default wait-forever behavior). Queue tests (`tests/queue_tests.rs`) cover
the sliding-window rate limit (burst up to the limit, queueing beyond it, non-completions paths
included) and the concurrency cap (exact in-flight count against a held upstream, the slot held
until a streaming response ends, nothing queued without limits). Backoff tests
(`tests/backoff_tests.rs`) cover the 429 handling (transparent verbatim resend after the
`retry-after` hint and after the base cooldown, the cooldown shared and doubled by concurrent
429s, pass-through once the resends are spent, and the unchanged pass-through without
`rateLimit`). Logging integration tests
(`tests/logging_tests.rs`) cover chat classification (continuations, retries, sub-chat subsets
branching into separate chats, edited-history forks), raw + assembled storage for streaming and
non-streaming responses, tool-call and tool-result persistence to `messages`, upstream failure
capture, pre-injection request bodies, and the schema-version guard. Decisions tests
(`tests/decisions_tests.rs`, `tests/decisions_contract_tests.rs`) cover the provider chain (`any`
falling back on `4xx`, `5xx`, a timeout, an unreachable provider and a `2xx` without `answers`; the
remembered `4xx`; `502`/`504` once every provider failed; a specific model never falling back) and
the client contract (request validation, envelope unwrapping, per-provider keys, origin-relative
paths, several configured routes with `405`, and completions still going through the catch-all).
Decisions logging tests (`tests/decisions_logging_tests.rs`) cover the row a request leaves (its
fields, both raw bodies, the answering model and usage, a fallback, an exhausted chain, rejections
with `0` attempts, a request visible while in flight), the isolation between the completions and
the decisions tables, and the in-place upgrade of a version 2 database (plus the rejection of a
newer one). Reply-metadata tests (`tests/usage_logging_tests.rs`) cover the reply's `model` and
`usage` ending up in the `requests` row for a non-streaming reply and for a stream the client asked
usage for, a stream without a usage chunk, a failed exchange — and that the forwarded body is the
client's own (nothing asked for on its behalf).
