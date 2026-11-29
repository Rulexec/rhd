# frontend-proxy

Read-only web viewer for `rhd_ai_proxy` chat logging. Shows which conversations passed through
the proxy, their reconstructed content, and the raw request/response bytes of every exchange. A
second tab lists the requests the proxy served on its Decisions endpoint.

Dev-only tool: the JSON API lives in the Vite dev server middleware; there is no production
build story. The viewer never writes to the logging database.

## Prerequisites

- Node v24 (see [.nvmrc](.nvmrc))
- A `chats.sqlite3` produced by `rhd_ai_proxy` with `proxy.logging` enabled (see
  [../packages/rhd_ai_proxy/README.md](../packages/rhd_ai_proxy/README.md), "Chat logging")

## Setup

`VITE_PROXY_LOGS_PATH` must point at the directory containing `chats.sqlite3` — the same folder
as `proxy.logging.path` in the proxy YAML. The dev server refuses to start without it (the error
names the variable and what it must point at); it also aborts with a hint when the directory
exists but holds no `chats.sqlite3` yet (run the proxy once with logging enabled first), and
when the database's schema version (`PRAGMA user_version`) is anything other than 4:

- **2 or 3** — an older database. Start `rhd_ai_proxy` once with a current build: it upgrades an
  older database in place (adds what is missing; for v3 that is the `response_model` and `usage`
  columns, with NULL for existing rows), then reload this viewer.
- **0** — an unversioned database from before versioning. The proxy rejects it too: delete or move
  the file, then run the proxy once with logging enabled to start a fresh one.
- **newer than 4** — written by a newer `rhd_ai_proxy`. Update this viewer; do **not** delete the file.

```sh
npm install

# from inside frontend-proxy/:
VITE_PROXY_LOGS_PATH=../packages/rhd_ai_proxy/proxy-logs npm run dev
# → http://localhost:5174 (strictPort — fails loudly if the port is taken)

# or from the repo root via mise (same command under the hood):
VITE_PROXY_LOGS_PATH=../packages/rhd_ai_proxy/proxy-logs mise run dev-frontend-proxy
```

Relative paths resolve against `frontend-proxy/` (npm runs the dev script there), so use a
`../`-prefixed path or an absolute path.

## Using

- Chats sidebar lists logged chats (title, model, relative time, request count), most recently
  active first.
- Click a chat: the conversation view — the chat's normalized message sequence from the proxy's
  `messages` table (system/user/assistant/tool turns; assistant content markdown-rendered; tool
  calls with pretty-printed arguments and their results) plus a tail state for the latest
  request (⏳ while the response is in flight, an error note when the exchange failed). Every
  turn carries a `raw #N` button that opens the drill-down of the exchange it is attributed to:
  for history-sourced turns the request whose payload **first carried** the message (its raw
  request body is the history that was used), for responses the request that produced the
  reply.
- Index panel (right side, always shown next to the conversation): one-line entries for user
  messages and assistant responses that made no tool calls. Click an entry to scroll the
  conversation to that turn (it flashes briefly).
- Request timeline (below the conversation, **collapsed by default** — expand via its header):
  time, model, SSE badge, status — HTTP code, ⏳ in-flight, ERR — duration, and **price** per
  request. When the reply names another model than the one requested (a dated version, or what a
  router picked), the row shows it as `requested → actual` (hover for both spelled out). The
  price is what the upstream reported for that request (`usage.cost`, `$`-formatted, hover for the
  raw usage); requests logged before schema v4, failed exchanges and replies without a usage show
  no price. While collapsed with a request open, the header shows a `#N selected` hint.
- Click a turn's `raw #N` button: the drill-down opens **inline right after that message**
  (or right after the ⏳/✗ tail) with three tabs — **Raw Request** (original bytes before
  `extraBody` injection), **Raw Response** (verbatim SSE for streams), and **Assembled
  Reply** (the reconstructed assistant message) — and auto-scrolls into view. Click the
  same button again or its × Close to dismiss it; exactly one drill-down exists at a time.
- Click a request row in the timeline: the same drill-down, but placed below the timeline
  (you are already at the bottom when clicking there). The timeline keeps its collapse
  state either way; after a refresh, a drill-down whose anchored turn vanished falls back
  to this bottom placement.
- Refresh (header): re-fetches chats and the open selection; the selection is preserved and
  cleared only if it no longer exists after the refresh.
- **Decisions tab** (header, next to Chats): one row per request the proxy served on its Decisions
  endpoint, newest first, in a table — **Request** (`#id`, time, path, requested `model`),
  **Status** (HTTP code, the provider that answered, attempts, duration), **State**, **Questions**
  and **Results** (the reply's `answers`), each as pretty JSON; a string `state` is shown as plain
  text, in the same height-capped, internally scrolling container as the JSON cells (160px), so
  a long `state` does not stretch its row. A request still being served shows ⏳; a failed one
  shows its status in red and the reply's
  `error.message` under Results. Requests the proxy rejected itself (`400`, `404`) are listed too,
  with 0 attempts. Under the requested `model` the row names the model that actually served an
  `any` request (`→ <model>`, the reply's own `model`), and under the duration its price and token
  counts (`475 in · 74 out · $0.00002`) as the reply reported them — nothing for rows without a
  reply or a reported usage.
- The decisions list is **loaded lazily**: the newest 100 requests first, and the next 100 whenever
  you scroll to the bottom of the table (or press **Load more**). The footer shows how many of the
  logged requests are on screen. New requests logged while you scroll do not shift rows between
  pages. A failed "load more" keeps the rows on screen and offers **Retry**.
- Click a decisions row: its raw request and response bodies expand right below it; click the row
  again or × Close to dismiss. Refresh covers this tab as well: it reloads as many rows as are on
  screen. Switching back to Chats restores the chat you had open.
- A failed load — the list, or the detail of a row you clicked — shows the error in place of the
  table; press Refresh to reload.

## API (dev middleware)

| Endpoint                 | Returns                                              |
|--------------------------|------------------------------------------------------|
| GET /api/chats           | chat summaries with request counts, updated_at DESC  |
| GET /api/chats/:id       | chat + request summaries + derived conversation      |
| GET /api/requests/:id    | request metadata + raw bodies + assembled reply      |
| GET /api/decisions       | one page of decisions request summaries, newest first, no bodies |
| GET /api/decisions/:id   | one decisions request + its raw request and response |

`GET /api/decisions` takes `limit` (default 100, at most 1000) and `before` (the lowest id you
have; omit it for the newest rows) and answers `{ decisions, nextBefore, total }` — `nextBefore`
is the cursor to pass back for the next page, or `null` once the list ended. Anything else in
these two parameters is a 400.

Only GET is served (405 otherwise); unknown ids → 404; failures → 500 with a JSON error
envelope. The Zod schemas in [src/lib/api/schemas.ts](src/lib/api/schemas.ts) are the single
contract shared by the middleware and the browser client.

## Notes

- Conversation reconstruction: the view renders the proxy's normalized `messages` table
  (logging schema v4) — request histories diff-appended by the proxy plus assembled responses,
  in seq order. The projection columns (`content`, `tool_calls`, `tool_call_id`, `name`) are
  parsed server-side, so tool calls and tool results render as first-class turns without
  touching raw bodies. Per-request assembled replies stay reachable via each timeline row's
  drill-down. The `source` field (history/response) is still served by the API but no longer
  rendered — it is constant for non-assistant rows, and the per-turn `raw #N` button now
  carries the useful attribution (which exchange the turn belongs to).
- Tail states: the chat's latest request appends ⏳ while in flight or ✗ with the proxy error
  when it failed; a completed request appends nothing (its response row already ends the
  conversation — a completion without a parseable assembly is visible via the drill-down).
- Decisions tab: reads the proxy's `decision_requests` table (schema v3, plus the v4 reply
  columns). The list endpoint
  carries the projected `state`, `questions` and `answers` as parsed JSON and **no** bodies; the
  raw request and response bodies come from the detail endpoint of the row you open. A row whose
  `status` is null is still being served — or lost its reply when the proxy stopped. The list is
  paged (keyset, by id) so a database with thousands of requests stays fast to open; the chats
  list has no paging or filtering.
- Price and serving model come from the reply alone (schema v4 columns `response_model` and
  `usage`, in both request tables): the server maps them to `responseModel`, the parsed `usage`
  and `cost` (= `usage.cost`, when it is a number). Nothing is computed or estimated from token
  counts, and the proxy never asks an upstream for usage — a request shows a price only when its
  reply carried one (OpenRouter reports it on every reply; elsewhere a stream carries `usage`
  only when the client asked with `stream_options.include_usage`). Rows logged before v4 read
  `null` and show nothing. Formatting lives in `src/util/usage.ts`.
- Raw bodies cross the API as UTF-8 text (lossy on invalid bytes) and can be large — the O(N²)
  storage note in the proxy README applies; the views render them as plain preformatted text.
- The database is opened in normal mode, not `readonly` (a WAL database cannot be opened
  read-only when no writer is attached — `-shm` recovery needs write access), with a 5 s busy
  timeout so concurrent proxy writes don't fail viewer reads. Read-only behavior is enforced by
  the query layer, which contains only `SELECT` statements; see
  [src/server/queries.ts](src/server/queries.ts).
- Assistant markdown is rendered with `marked` without a sanitizer — every assistant row with
  string content is rendered as markdown; non-string content falls back to plain text or pretty
  JSON. The tool trusts its own local logging database; do not point it at untrusted databases.

## Development

```sh
npm run check   # svelte-check
npm run test    # vitest (component tests jsdom, server tests node)
```

Or via mise from the repo root: `mise run check-frontend-proxy` / `mise run test-frontend-proxy`
(`mise run check` includes the svelte-check alongside the cargo checks).
