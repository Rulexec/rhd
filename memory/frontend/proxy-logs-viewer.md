# Proxy Logs Viewer (frontend-proxy)

Read-only Svelte 5 + MobX web app that visualizes the chat-logging SQLite database produced by
`rhd_ai_proxy`'s `proxy.logging` feature. Dev-only tool run via vite dev on port 5174
(`strictPort`). Sibling of `frontend/`, not a route inside it. Two header tabs: **Chats** (the
completions log) and **Decisions** (the requests served by the proxy's Decisions endpoint).

## What it does

- Chats sidebar: logged chats (title, model, relative time, request count), most recently
  active first.
- Chat detail: the chat's normalized conversation from the logging `messages` table (schema v5,
  joined with content-addressed `blobs`) — system/user/assistant/tool turns in seq order,
  assistant content markdown-rendered, tool calls with pretty-printed arguments, tool results
  with name/`tool_call_id` — plus a tail state for the latest request (⏳ in-flight, ERR failed).
  Every turn (including the tail) has a `raw #N` button opening the drill-down of its attributed
  exchange: the request whose history first carried the message, or that produced the response —
  so "what history was used" is one click away without scanning the raw-requests list.
- Index panel (right, always shown with a loaded chat): one-line entries for user messages and
  tool-less assistant responses; clicking scrolls the conversation to the turn and flashes it.
- Request timeline (below the conversation): HTTP status, duration, SSE badge — **collapsed by
  default** (toggle header; a `#N selected` hint appears while collapsed with a request open).
  Each row also shows the request's **price** (`$…`, what the upstream reported; empty without
  one; hover = the raw usage) and, when the reply names another model than the requested one,
  `requested → actual` in the model cell (hover = both spelled out).
- Request drill-down: four tabs — **Raw Request** (byte-exact reconstructed pre-`extraBody` body),
  **Raw Response** (verbatim SSE for streams within 24h, or `— SSE stream pruned (older than 24h) —`
  once cleared by retention cleanup), **Assembled Reply** (assistant message incl. reasoning fields),
  and **Metadata** (serving model, full `usage` incl. `cached_tokens`, and `responseMeta` envelope
  fields). A turn's `raw #N` button renders it inline right after that message (or after the
  pending/error tail) and auto-scrolls it into view; a second click on the same button or its
  × Close dismisses it. Timeline row clicks render it below the timeline (bottom placement);
  the timeline keeps its collapse state.
- Refresh button (header): re-fetches everything visible, preserving the selection; a selection
  that vanished after the refresh is cleared (a 404 mid-refresh counts as vanished, not as an
  error). Covers the Decisions tab too (see below).
- Decisions tab: one row per decisions request (`decision_requests`), newest first, as a table
  with **Request** (`#id`, time, path, requested `model`), **Status** (HTTP code, the provider
  that answered, attempts, duration), **State**, **Questions** and **Results** (the reply's
  `answers`) columns. JSON values render as pretty JSON in height-capped `<pre>`s; a string
  `state` renders as plain text. Every value of these three columns — the string `state` included —
  sits in a container capped at 160px that scrolls internally, so a long `state` does not stretch
  its row. ⏳ while `status` is null (in flight, or the reply was lost
  when the proxy stopped); a failed request (status ≥ 400) shows its status in red and the
  reply's `error.message` under Results. Proxy rejections (`400`, `404`) are listed with
  0 attempts. Under the requested `model`, an `any` request names the model that actually served
  it (`→ <model>`, the reply's own `model`); under the duration, its price and token counts
  (`475 in · 74 out · $0.00002`) as the reply reported them — nothing for rows without a reply.
- The decisions list is lazy-loaded in pages of 100 (`DECISIONS_PAGE_SIZE`): the first page on
  the first visit, then each next page when the table's footer comes near the viewport
  (`IntersectionObserver` on the footer cell, rooted in the scroll container) or on its
  **Load more** button. The footer shows `N of total requests shown`. A failed load-more keeps
  the rows and shows the error + **Retry** under the list (not in place of it).
- Clicking a decisions row expands `DecisionDetailView` right below it (a table row with
  `colspan=5`): the raw request and response bodies as two `RawBodyView`s, plus × Close; its
  header names the serving model and the usage when reported. A
  second click on the row closes it. Rows are focusable `<tr>`s with `aria-expanded`.

## Running

- `VITE_PROXY_LOGS_PATH` env var → directory containing `chats.sqlite3` (same semantics as
  `proxy.logging.path` in the proxy YAML). Relative paths resolve against `frontend-proxy/`.
- Fail-fast: dev server aborts at config load when the variable is unset (error names it),
  when the database file is missing (error says to run the proxy with logging enabled first),
  and when `PRAGMA user_version` ≠ 5. That error names the direction: a stamped older database
  (2, 3, or 4) must be migrated offline with `rhd_ai_proxy migrate <path>` (with the proxy
  stopped); an unversioned one (0) must be deleted or moved (the proxy rejects it too); a newer
  one was written by a newer `rhd_ai_proxy` — update the viewer, do not delete the file.
- `mise run dev-frontend-proxy`, `mise run check-frontend-proxy`, `mise run test-frontend-proxy`
  (the check task is part of the repo-wide `mise run check` group).

## Architecture

- A Vite plugin (`src/server/plugin.ts`) installs a connect middleware on the dev server; it
  opens the SQLite database once via `better-sqlite3` in **normal** mode — a WAL database cannot
  be opened read-only when no writer is attached (`-shm` recovery needs write access) — with a
  5 s busy timeout so concurrent proxy writes don't fail viewer reads. Read-only is enforced by
  the query layer (`src/server/queries.ts` contains only `SELECT`s; no write routes exist,
  non-GET → 405).
- Reply metadata (schema v4 columns `response_model`, `usage` on `requests` and
  `decision_requests`) is mapped by one helper, `toReplyMeta` in `queries.ts`, into
  `responseModel` (string|null), `usage` (the parsed object, or the raw text when the column is
  not JSON) and `cost` (= `usage.cost` when it is a number, else null). The fields are shared by
  `RequestSummary` and `DecisionSummary` (`ReplyMetaFields` in `schemas.ts`). `cost` is always a
  plain number or null at the API boundary, so no component re-parses `usage` for it.
- `JSON API served by the middleware: `GET /api/chats`, `GET /api/chats/:id`,
  `GET /api/requests/:id`, `GET /api/decisions?limit=&before=`, `GET /api/decisions/:id`;
  unknown ids → 404, bad `limit`/`before` → 400, failures → 500 with a JSON error envelope.
  The Zod schemas in
  `src/lib/api/schemas.ts` are the single contract shared by server and client — shapes cannot
  drift.
- Client: one MobX root store `ProxyLogsStore` (`makeAutoObservable`, generator-method flows,
  public observable fields) plus a fetch-based API client with a DI interface (`ProxyLogsApi`)
  and context injection — the same conventions as the main frontend (see
  [MEMORY.md](MEMORY.md)): `mobxObservable` bridge, `$derived` bindings, component harness
  tests with a mocked store in Svelte context.

## Key decisions

- Separate sibling app, no shared npm package — small utils (`mobxObservable`, `yieldPromise`)
  are duplicated; extract only if a third consumer appears.
- Conversation = the `messages` table, not raw-body parsing. The proxy diff-appends request
  histories and appends assembled responses into normalized rows; the viewer maps them to turns
  in seq order and parses the projection columns (`content`, `tool_calls`) server-side, so tool
  calls/results are first-class without parsing raw blobs. A pending/error tail is appended for
  the latest request; a completed request adds no tail (its response row ends the conversation).
- Every assistant row with string content renders as markdown (not just the newest reply);
  non-string content renders as pretty JSON. Per-request assembled replies stay reachable via
  the timeline drill-down.
- Row classification: in-flight = `status NULL` **and** `error NULL`; check `error` first — a
  failed exchange also has `status NULL`.
- The `source` field (history/response) is served by the API but not rendered: it is constant
  (`history`) for system/user/tool rows and near-default (`response`) for assistant rows; the
  per-turn `raw #N` button carries the useful attribution instead.
- Timeline collapse is UI-local `$state` inside `RequestTimeline` (no props/events); opening a
  request from a turn button deliberately leaves it collapsed — the inline drill-down
  auto-scrolls into view.
- Drill-down placement uses an anchor model: the store keeps `openRequestAnchor` — the
  anchored turn's `seq`, `'tail'`, or `null` (bottom section below the timeline, used by
  timeline rows). Exactly one drill-down exists at a time; turn buttons toggle (same request
  already open at the same anchor closes it), and toggle identity is the turn, not the
  requestId — sibling turns sharing a requestId re-anchor instead of closing. If the anchored
  turn no longer exists after a refresh (e.g. the tail completed into a response row), the
  drill-down falls back to the bottom placement instead of vanishing. `openRequest` applies
  its fetched detail only when the selection still targets that request (stale-apply guard),
  so closing or re-targeting mid-flight cannot resurrect a zombie detail.
- Index panel + scroll orchestration live in `ChatDetailView`: turn anchors are
  `data-turn-seq` attributes, the flash is a `:global(.turn-flash)` class toggled imperatively
  (defined in `ConversationView` so it travels with turn styles), and all `scrollIntoView` calls
  go through a jsdom guard (`scrollIntoViewSafe`) so component tests exercise the wiring.
- Header tabs (`ViewerTabs`) are controlled: `active` comes from the store's `activeView` and
  clicks dispatch `tabChange`; `App.svelte` calls `store.setView`. While Decisions is active the
  chats layout is only unmounted — its selection lives in the store (plus `App`'s local
  `selectedChatId`), so switching back restores it.
- The Decisions list is paged (keyset by id: `before` = lowest id fetched, so rows logged
  meanwhile do not shift pages; the response carries `nextBefore` and `total`). `setView('decisions')`
  starts `loadDecisions()` (first page) unless `decisionsLoaded` (or a load is in flight); later
  switches do not refetch. `loadMoreDecisions()` appends the next page — a no-op unless loaded
  with `decisionsCursor !== null` and none in flight; its failure lands in `decisionsLoadMoreError`
  (under the list). `refresh()` reloads as many rows as are on screen (page by page above
  `MAX_DECISIONS_PAGE_SIZE`) and its decisions part is independent of its chats part: each
  reports failures in its own error field (`decisionsError` vs `chatsError`), neither blocks the
  other, a vanished selection is closed and a 404 on the way counts as vanished. A load-more
  fetched against a list that a refresh replaced meanwhile is dropped (`#decisionsEpoch`).
- `openDecision` has the same stale-apply guard as `openRequest` (the fetched detail is applied
  only while the selection still targets that id). Its failure lands in `decisionsError` — the
  store has one error field for all decisions failures — and `DecisionsView` shows that error in
  place of the table, so a failed detail-open hides the list until the next Refresh (a tab switch
  does not clear it once the list has loaded). Known trade-off of the single error field, kept
  as planned: unlike `openRequest` on the chats tab, which fails into `detailError` and leaves
  the timeline usable.
- Decisions payloads: the list endpoint ships the projected `state` / `questions` / `answers`
  parsed (same `parseJsonText` fallback as `messages.content`) and **no** bodies; the detail
  endpoint adds both bodies as UTF-8 text (lossy). Results is `answers`, or `error.message` when
  the reply carries an error. No per-attempt outcome, paging, filtering or auto-refresh (the
  database has none of the former; the rest are follow-ups, like for chats).
- Raw bodies cross the API as UTF-8 text (lossy on invalid bytes); server-side `codec.ts`
  reconstructs byte-exact span templates and zstd-decompresses blobs via Node's built-in
  `node:zlib.zstdDecompressSync` (no extra npm dependency; see [proxy-logging-storage.md](../proxy-logging-storage.md)).
  JSON is pretty-printed client-side, SSE shown verbatim, both in height-capped `<pre>` blocks.
- Price and serving model are shown exactly as the upstream reported them, never estimated: no
  price table, no token-count arithmetic (`cost` is `usage.cost` or null). The proxy asks for none
  of it — what a reply carries is the upstream's call (OpenRouter: every reply, streams included
  via a final usage chunk; an OpenAI-convention upstream: on a stream only with
  `stream_options.include_usage`). The requested `model` is never replaced — the actual one is
  added (`→ …`) only when the reply names a different one, so a plain request looks unchanged.
  Rows without a reported cost show an empty price cell rather than a dash, to keep lists of
  pre-v4 rows readable; the raw `usage` sits in a tooltip.
- Assistant markdown renders via `marked` without a sanitizer — the tool trusts its own local
  logging database; do not point it at untrusted databases.

## Where things live

- Server: `frontend-proxy/src/server/{index,plugin,db,codec,queries,routes,fixture}.ts` (`fixture.ts`
  duplicates the proxy's v5 schema DDL — provenance: `packages/rhd_ai_proxy/src/logging/schema.rs`
  — and stamps `user_version = 5`; `codec.ts` + `codec.test.ts` implement zstd decompression and
  `0x00`/`0x01` binary template reconstruction)
- Contract: `frontend-proxy/src/lib/api/schemas.ts`
- Client API: `frontend-proxy/src/lib/api/{ProxyLogsApi,proxyLogsApiImpl}.ts`
- Store: `frontend-proxy/src/stores/ProxyLogsStore.ts` (tests split: `ProxyLogsStore.test.ts`
  for chats, `ProxyLogsStoreDecisions.test.ts` for the decisions tab,
  `ProxyLogsStoreDecisionsPaging.test.ts` for its lazy loading); the page-by-page fetch helper
  is `frontend-proxy/src/stores/decisionsPaging.ts`
- Components: `frontend-proxy/src/lib/components/*.svelte` — the Decisions tab is
  `ViewerTabs`, `DecisionsView` and `DecisionDetailView`, each with a `*Harness.svelte` and a
  `*.test.ts` (`DecisionsViewLoadMore.test.ts` covers the lazy-loading footer)
- Server tests: `frontend-proxy/src/server/decisions.test.ts` (row mapping, detail, HTTP) and
  `decisionsPaging.test.ts` (keyset paging, query validation); the reply-metadata mapping (cost
  only from a numeric `usage.cost`, corrupt columns passed through) is covered in
  `decisions.test.ts` and `queries.test.ts`
- Formatting: `frontend-proxy/src/util/usage.ts` (+ `usage.test.ts`) — `formatCost`,
  `formatTokens` (both the `prompt_tokens`/`completion_tokens` and the `input_tokens`/
  `output_tokens` names), `formatUsage`, `usageTooltip`

## Related

- [rhd_ai_proxy chat logging](../../packages/rhd_ai_proxy/README.md#chat-logging) — what gets
  logged and the SQLite schema
- [frontend-proxy README](../../frontend-proxy/README.md) — setup and usage
