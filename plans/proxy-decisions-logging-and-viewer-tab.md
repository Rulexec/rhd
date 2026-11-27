# Plan: Decisions logging in `rhd_ai_proxy` + a Decisions tab in `frontend-proxy`

## Goal

1. `rhd_ai_proxy`: with `proxy.logging` on, every request served by the Decisions endpoint is
   written to a new table `decision_requests` in the existing logging database (`chats.sqlite3`),
   next to the completions tables.
2. `frontend-proxy`: a new **Decisions** tab renders those rows as a table with **State**,
   **Questions** and **Results** columns; the raw request and response are one click away.

## Context (verified)

- Nothing is written today. The only logging call site is `handle_proxy`
  (`packages/rhd_ai_proxy/src/proxy/mod.rs:150-164`), gated by `is_completions_path` and by
  `extract_candidate` (needs a non-empty `messages` array). `handle_decisions` never imports
  `crate::logging`. Stated as intentional in `packages/rhd_ai_proxy/README.md:236`,
  `memory/configuration.md:60` and the non-goals of `plans/proxy-decisions-endpoint.md`.
- The schema is version 2 (`SCHEMA_VERSION` in `src/logging/schema.rs`, stamped in
  `PRAGMA user_version`). `apply_schema` accepts a fresh file or version 2 and rejects everything
  else with `LoggingError::IncompatibleSchema` ("delete or move the file"). There is no migration.
- `handle_decisions` (`src/proxy/decisions.rs:139`) reads the whole body, resolves the provider
  chain, and every exit funnels through `respond()` (`src/proxy/decisions/reply.rs:125`):
  rejections through `reject()`, a success and an exhausted chain directly. `respond()` already
  holds the final `(status, body)` right after serializing the reply.
- `Reply { status, body, provider, headers }` carries the answering provider; `attempted` counts
  the providers tried. No per-attempt record is kept.
- Viewer: header + chats sidebar + chat detail (`frontend-proxy/src/App.svelte`), one MobX store
  `ProxyLogsStore`, a read-only JSON API served by a Vite middleware (`routes.ts` → `queries.ts`,
  SELECT only), Zod schemas shared by server and client, and a duplicated DDL in
  `src/server/fixture.ts`. The viewer rejects any database whose `user_version` is not 2
  (`src/server/db.ts`).
- File sizes: `src/logging/db.rs` 441 lines, `tests/logging_tests.rs` 925,
  `frontend-proxy/src/server/queries.test.ts` 439, `src/stores/ProxyLogsStore.test.ts` 382. All new
  code and all new tests go into new files; `db.rs` gets a one-keyword change plus a message.

## Settled decisions

| Decision | Choice | Source |
|---|---|---|
| Storage | One new table `decision_requests` in the existing logging database, behind the existing `proxy.logging` switch | user ("separate table") |
| Schema version | 3. A stamped v2 database is upgraded in place when the proxy opens it. An unversioned v1 file and newer versions are still rejected | user |
| Row granularity | One row per client request, not per provider attempt: `attempts` = providers tried, `provider` = the one that answered | architect |
| What is logged | Every `POST` on a decisions path once its body has been read: successes, exhausted chains and proxy rejections (400 / 404). An unreadable body (over 50 MiB, broken stream) leaves no row | user |
| Write points | Insert on arrival, before validation and forwarding; update with the reply at the single exit `respond()`. `status IS NULL` means in flight | architect (mirrors completions) |
| Results column | The reply's `answers` object; on a failed request the reply's `error.message` | architect |
| Tab | Header tabs Chats / Decisions. The Decisions view is a table with Request, Status, State, Questions, Results columns | user |
| Raw bodies | Stored as bytes; shown on click through `GET /api/decisions/:id` | user |
| Per-provider attempt outcomes | Not in v1 | user |
| Logging failures | Best-effort: `tracing::warn`, never affects the response | existing convention |
| Reply write | Awaited before the response is returned, like completions: tests can assert right after the response | architect |

## Architecture

### Database (schema v3)

```sql
-- One row per request served by the Decisions endpoint. Inserted on arrival
-- with the projected request fields; completed with the reply.
CREATE TABLE IF NOT EXISTS decision_requests (
    id            INTEGER PRIMARY KEY,
    ts            TEXT NOT NULL,
    path          TEXT NOT NULL,
    -- The client's top-level `model` as requested: the anyModel alias or a listed model.
    model         TEXT,
    -- HTTP status sent to the client; NULL while the request is in flight.
    status        INTEGER,
    -- Arrival to reply, in ms.
    duration_ms   INTEGER,
    -- `error.message` of a failed reply; NULL on success.
    error         TEXT,
    -- Name of the provider that answered; NULL when none did.
    provider      TEXT,
    -- Providers tried; 0 when the proxy rejected the request.
    attempts      INTEGER,
    -- Request `state` and `questions`, reply `answers`: compact JSON text.
    state         TEXT,
    questions     TEXT,
    answers       TEXT,
    -- The request exactly as received and the JSON reply exactly as sent.
    request_body  BLOB NOT NULL,
    response_body BLOB
);
```

- `ORDER BY id DESC` uses the rowid; no index is needed.
- `state` and `questions` are `NULL` when the key is absent or `null`; otherwise the value is
  stored as it is, whatever its shape (nothing is validated).
- Upgrade rule in `apply_schema`: a stamped version below the current one is upgraded by
  re-applying `SCHEMA` and stamping the new version. This is safe because every statement is
  `CREATE … IF NOT EXISTS`: existing tables are left alone and only what is missing is created.
  The invariant to write into the doc comment: **upgrades are additive**; a future change that
  alters existing tables needs an explicit step there.
- Two proxy processes opening the same v2 file at once both re-apply and both stamp 3. Harmless.

### Proxy write path

```mermaid
flowchart TD
    A[POST on a decisions path] --> B[read body]
    B -- unreadable --> R0[400 - not logged]
    B --> L1[insert row - status NULL]
    L1 --> P{body and model accepted}
    P -- no --> RJ[reject 400 or 404 - attempts 0]
    P -- yes --> C[provider chain]
    C -- valid answer --> OK[reply 200]
    C -- chain exhausted --> FL[reply 4xx or 5xx]
    RJ --> RESP[respond - the single exit]
    OK --> RESP
    FL --> RESP
    RESP --> L2[update row with status, provider, attempts, answers, reply bytes]
    L2 --> OUT[response to the client]
```

- `src/logging/decisions.rs` (new) owns everything Decisions-specific; `db.rs` only makes its
  `conn` field `pub(super)` so the module can lock the connection the way `db.rs` does.

  ```rust
  pub struct DecisionLog { db: Arc<LoggingDb>, request_id: i64, started: Instant }

  pub struct NewDecision {
      pub ts: String, pub path: String, pub model: Option<String>,
      pub state: Option<String>, pub questions: Option<String>,
      pub request_body: Vec<u8>,
  }
  pub struct DecisionCompletion {
      pub status: u16, pub duration_ms: i64, pub error: Option<String>,
      pub provider: Option<String>, pub attempts: u32,
      pub answers: Option<String>, pub response_body: Vec<u8>,
  }

  /// `model`, `state`, `questions` of a request body. Tolerant: not a JSON object → no fields.
  fn request_fields(raw: &[u8]) -> DecisionFields
  /// `answers` and `error.message` of a reply body.
  fn reply_fields(reply: &[u8]) -> (Option<String>, Option<String>)

  /// None when logging is off or the insert failed (warned).
  pub async fn start_decision_logging(
      db: Arc<LoggingDb>, path: &str, raw: &[u8], timings: &ExchangeTimings,
  ) -> Option<DecisionLog>
  /// No-op without a log. Best-effort.
  pub async fn finish_decision_logging(
      log: Option<DecisionLog>, status: u16, reply: &[u8],
      provider: Option<&str>, attempts: u32,
  )

  impl LoggingDb {
      pub fn record_decision(&self, record: &NewDecision) -> Result<i64, LoggingError>
      pub fn complete_decision(&self, request_id: i64, completion: &DecisionCompletion)
          -> Result<(), LoggingError>
  }
  ```

  - Both methods: lock, `BEGIN IMMEDIATE`, one statement, commit, `debug!` line — the shape of
    `record_request` / `complete_request`.
  - SQL: `INSERT INTO decision_requests (ts, path, model, state, questions, request_body) VALUES
    (?1 … ?6)` and `UPDATE decision_requests SET status, duration_ms, error, provider, attempts,
    answers, response_body WHERE id = ?1`.
  - `started` is `timings.request_received()`, so `duration_ms` is the whole exchange.
- Hook in `handle_decisions`, right after the body is read and before `parse_request`:
  `start_logging`-style match on `state.logging`, then `timings.mark_db_record()` (called
  unconditionally, as `handle_proxy` does, so `db_record_ms` in the timing summary covers the
  arrival insert). `mark_db_persist` is **not** called: `stream_done` is first-mark-wins on this
  path, so with a fallback the number would include the later providers' time.
- `respond()` becomes `async` and takes `log: Option<DecisionLog>`. After the reply is serialized
  (including the 500 fallback for a serialization failure, so the row shows what the client got)
  it awaits `finish_decision_logging`, then does what it does today. `reject()` becomes `async`
  too and forwards its `log`; the unreadable-body rejection passes `None`.
- `tracing`: `bodies are never logged` stays true. One `debug!` per write.

### Viewer

```mermaid
flowchart LR
    T[ViewerTabs] --> S[ProxyLogsStore]
    S --> A1[GET /api/decisions]
    S --> A2[GET /api/decisions by id]
    A1 --> Q1[listDecisions - newest first - no raw bodies]
    A2 --> Q2[getDecisionDetail]
    Q1 --> V[DecisionsView - State, Questions, Results]
    Q2 --> D[DecisionDetailView - raw request and response]
```

Contract (`src/lib/api/schemas.ts`):

```ts
DecisionSummarySchema = z.object({
  id: z.number().int(),
  ts: z.string(),
  path: z.string(),
  model: z.string().nullable(),          // the client's `model` as requested
  status: z.number().int().nullable(),   // null while in flight
  durationMs: z.number().int().nullable(),
  error: z.string().nullable(),          // error.message of a failed reply
  provider: z.string().nullable(),       // who answered
  attempts: z.number().int().nullable(), // providers tried
  state: z.unknown(),                    // parsed request `state`
  questions: z.unknown(),                // parsed request `questions`
  answers: z.unknown()                   // parsed reply `answers`
});
DecisionsResponseSchema = z.object({ decisions: z.array(DecisionSummarySchema) });
DecisionDetailSchema = z.object({
  summary: DecisionSummarySchema,
  requestBody: z.string(),               // UTF-8 text, lossy
  responseBody: z.string().nullable()
});
```

- `GET /api/decisions` → newest first, no raw bodies. `GET /api/decisions/:id` → detail, 404 for
  an unknown id. The three JSON-text columns are parsed server-side (same `parseJsonText`
  fallback as `messages.content`).
- Store: `activeView: 'chats' | 'decisions'` (default `'chats'`), `_decisions`,
  `decisionsLoaded`, `decisionsLoading`, `decisionsError`, `selectedDecisionId`,
  `decisionDetail`. `setView(view)` loads the list the first time the tab is opened.
  `openDecision(id)` has the same stale-apply guard as `openRequest`. `refresh()` also reloads
  the decisions list whenever it has been loaded, and the open decision detail; a vanished
  selection is closed, a decisions failure lands in `decisionsError` (not `chatsError`).
- UI: `ViewerTabs.svelte` (controlled: `active` prop, `tabChange` event; the pattern of
  `frontend/src/lib/components/TabView.svelte`, duplicated on purpose like the other small utils).
  `DecisionsView.svelte`: one row per request — Request (`#id`, time, path, model), Status
  (code, provider, attempts, duration; ⏳ while `status` is null), State, Questions, Results
  (pretty JSON in height-capped `<pre>`; a string `state` renders as plain text). A failed
  request shows its status in red and the `error` text in Results. Clicking a row toggles
  `DecisionDetailView.svelte` right below it: two `RawBodyView`s (Request, Response) and × Close.
- `App.svelte`: the tabs sit in the header between the title and the Refresh button; the Decisions
  view replaces the chats layout while active. The chat selection stays in the store, so switching
  back restores it.

## Todos

### 1. Proxy: schema v3 and the in-place upgrade

Files: `packages/rhd_ai_proxy/src/logging/schema.rs`, `src/logging/db.rs`.

- `SCHEMA_VERSION = 3`; add the `decision_requests` DDL to `SCHEMA` (after `messages`, before
  the last index); rewrite the module doc: v3 adds the table, stamped older versions are upgraded
  in place, upgrades are additive.
- `apply_schema`: keep the early return for the current version; `(0, false)` stays the fresh
  path; add `(found, true) when 0 < found < SCHEMA_VERSION` → `execute_batch(SCHEMA)`, stamp,
  `Ok`; everything else is rejected as today.
- `db.rs`: `conn` becomes `pub(super)`; the `IncompatibleSchema` message names both remedies, since
  after this change it only fires for a legacy v1 file and for a newer database:
  "…; an unversioned database must be deleted or moved to start fresh, a newer one needs a newer
  rhd_ai_proxy". No other change to the file.
- Unit tests in `schema.rs`: the fresh-database test counts 6 tables; new
  `stamped_v2_database_is_upgraded_in_place` (apply v3, `DROP TABLE decision_requests`, stamp 2,
  insert a `chats` row → `apply_schema` succeeds, version 3, table back, row still there,
  second call is a no-op); `v1_database_without_version_is_rejected` and
  `future_schema_version_is_rejected` keep passing unchanged.

### 2. Proxy: `src/logging/decisions.rs`

- New module as specified above, with `now_rfc3339`, `LoggingDb` and `LoggingError` from
  `logging::db`. Keep the file under 400 lines; if the unit tests push it over, move them to
  `src/logging/decisions_tests.rs` (the `config_tests.rs` pattern).
- `src/logging/mod.rs`: `pub mod decisions;`, re-export `DecisionCompletion`, `DecisionLog`,
  `NewDecision`, `finish_decision_logging`, `start_decision_logging`; extend the module doc
  ("…and every Decisions request").
- Unit tests: `request_fields` (string state, array state with media parts, missing and `null`
  fields, non-object and non-JSON bodies); `reply_fields` (answers, error message, error without
  a message, non-JSON); a `record_decision` → `complete_decision` round trip on a temp database.

### 3. Proxy: the hook

Files: `src/proxy/decisions.rs`, `src/proxy/decisions/reply.rs`.

- `handle_decisions`: the unreadable-body exit passes `None`; after `mark_body_read()` start the
  logging, then `mark_db_record()`; pass the `log` into every `reject` and `respond` call and
  `.await` them.
- `reply.rs`: `respond(reply, attempts, timings, log)` and `reject(timings, log, status, reason,
  message)` become `async`; the write happens after serialization and before
  `overwrite_attempts` / `emit_summary`.
- The existing `tests/decisions_tests.rs` and `tests/decisions_contract_tests.rs` must pass
  unchanged (they run with `logging: None`).

### 4. Proxy: integration tests

- `tests/decisions_support/mod.rs`: add `spawn_proxy_with_logging(target, target_api_key,
  decisions, logging_dir) -> (u16, PathBuf)`; `spawn_proxy` delegates to it with no logging.
- New `tests/decisions_logging_tests.rs` (own copies of `temp_logging_dir` and the `wait_for`
  poll helper, like `logging_tests.rs`):
  - Success: one row with `path`, `model`, `status 200`, `provider`, `attempts 1`, `error NULL`,
    `state` / `questions` equal to the compact JSON of the sent fields, `answers` equal to the
    reply's `answers`, `request_body` byte-equal to what the test sent, `response_body`
    byte-equal to what the client received, `duration_ms` set.
  - Fallback (`/fail503` then `/ok`): `provider` is the second, `attempts 2`.
  - Failed chain (two `/fail503`): `status 503`, `provider NULL`, `attempts 2`, `answers NULL`,
    `error` is the upstream message.
  - Rejections: unknown model → `404`, `attempts 0`; `not json` body → `400` with `model`,
    `state`, `questions` NULL and the bytes preserved.
  - In flight: a `/hang` provider with a 1 s timeout, the request on a spawned task; once the row
    exists `status` and `response_body` are NULL; after the response the row reads `504`.
  - Isolation: a completions request lands in `chats` / `requests` and not in
    `decision_requests`; a decisions request the other way round. This is the guard test that was
    missing so far.
  - Upgrade: a hand-crafted v2 file (v2 DDL, a chat row, `user_version = 2`) opens, reads back as
    version 3 with the chat row intact and accepts a decisions row; a file stamped 4 still fails
    with `IncompatibleSchema`.

### 5. Viewer server

Files: `frontend-proxy/src/server/{db,fixture,queries,routes}.ts`, tests.

- `db.ts`: `EXPECTED_LOGGING_SCHEMA_VERSION = 3`; the error names the direction: an older
  database → "Start rhd_ai_proxy once with a current build — it upgrades an older database in
  place"; a newer one → "written by a newer rhd_ai_proxy: update this viewer. Do not delete the
  file".
- `fixture.ts`: copy the v3 DDL from `schema.rs` (provenance comment); add
  `seedDecision(db, seed)` — the row's columns, with `state` / `questions` / `answers` serialized
  as compact JSON the way the proxy stores them — returning the id.
- `queries.ts`: `listDecisions` (newest first, selects no body columns, parses the three JSON
  columns) and `getDecisionDetail` (adds both bodies as text; null for an unknown id).
- `routes.ts`: `matchApiRoute` gains `{ route: 'decisions' }` for `/api/decisions` and
  `{ route: 'decision-detail', decisionId }`; the middleware serves both with the final schema
  validation; 404 for an unknown id.
- Tests: new `src/server/decisions.test.ts` (node environment): the two route matches, newest
  first, parsed JSON columns, NULL → null, no body keys in the list payload, HTTP 200 for the list
  and the detail, 404 for an unknown id, empty table → `[]`. In `server.test.ts`: the "newer
  version" test stamps `EXPECTED_LOGGING_SCHEMA_VERSION + 1` and expects the "update this viewer"
  wording; add "rejects a v2 database and names the in-place upgrade".

### 6. Viewer contract and API client

Files: `src/lib/api/schemas.ts`, `proxyLogsApiImpl.ts`, `ProxyLogsApi.ts`.

- The three schemas above with their exported types.
- `listDecisions()` → `GET /api/decisions`, `getDecisionDetail(id)` → `GET /api/decisions/${id}`;
  both added to the `ProxyLogsApi` interface and the default implementation.

### 7. Viewer store

File: `src/stores/ProxyLogsStore.ts`; tests in new `src/stores/ProxyLogsStoreDecisions.test.ts`
(the existing test file is at 382 lines).

- State and flows as specified in Architecture. `setView` is a plain action that starts
  `loadDecisions()` when the list was never loaded.
- Tests: initial state; `setView('decisions')` loads once and later switches do not refetch;
  `setView('chats')` fetches nothing; `loadDecisions` error → `decisionsError`;
  `openDecision` applies only while the selection still targets the id; `closeDecision`;
  `refresh` reloads decisions once loaded, keeps an existing selection, closes a vanished one,
  routes a decisions failure to `decisionsError`.

### 8. Viewer UI

New: `src/lib/components/ViewerTabs.svelte`, `DecisionsView.svelte`,
  `DecisionDetailView.svelte`, their `*Harness.svelte` files and `*.test.ts`. Modified:
  `src/App.svelte`.

- `ViewerTabs`: two buttons with `role="tab"` and `aria-selected`, `data-testid="tab-chats"` /
  `tab-decisions`, dispatching `tabChange`.
- `DecisionsView`: `StatusMessage` for loading / error / empty ("No logged decisions yet — send a
  request to the proxy's Decisions endpoint and press Refresh"), then the five-column table in a
  scrolling container; rows are focusable with `aria-expanded`; clicking toggles the detail row.
- `DecisionDetailView`: `RawBodyView` ×2 and × Close.
- `App.svelte`: `ViewerTabs` in the header; `activeView` from the store; `DecisionsView` instead of
  the chats layout while the Decisions tab is active.
- Tests: tabs render and dispatch; the view's empty / loading / error states; a string state as
  plain text and object values as pretty JSON; ⏳ row; failed row with status and error; row click
  calls `openDecision` and a second click `closeDecision`; the detail shows both bodies and Close.

### 9. Docs and memory

- `packages/rhd_ai_proxy/README.md`: intro and "What it does" bullets mention decisions logging;
  "Decisions endpoint" paragraph replaces "nothing recorded in chat logging"; "Chat logging" →
  schema version 3 with the upgrade rule, the `decision_requests` row in the schema table, a
  "Decisions requests" sub-section (columns, in-flight `status NULL`, rejections logged, one SQL
  example), and a note that the two commits per request share the completions database and its
  best-effort rules; "Development" lists `tests/decisions_logging_tests.rs`.
- `packages/rhd_ai_proxy/proxy.example.yaml`: the `logging` comment mentions decisions.
- `frontend-proxy/README.md`: schema version 3 and the upgrade hint in Setup; the Decisions tab
  in Using; the two endpoints in the API table.
- Memory: `memory/configuration.md` (the Decisions "Logging" bullet),
  `memory/jev-models.md` (a "Logged when `proxy.logging` is on" line under "Through
  `rhd_ai_proxy`"), `memory/frontend/proxy-logs-viewer.md` (schema v3, the tab, the endpoints,
  key decisions), `memory/file-structure.md` (`logging/decisions.rs`,
  `tests/decisions_logging_tests.rs`, new viewer components).

### 10. Verification

```sh
cargo test -p rhd_ai_proxy
cargo clippy -p rhd_ai_proxy --all-targets
mise run check-cargo
mise run check-large-files      # read the output: no new file over 400 lines
npm --prefix frontend-proxy run check
npm --prefix frontend-proxy run test
```

Smoke test outside the repo, on a **copy** of a real v2 `chats.sqlite3`: start the new proxy with
`logging` and `decisions` configured, confirm `PRAGMA user_version` is 3 and the chats are still
listed, send one `any` request and one with an unknown model, open the viewer's Decisions tab and
check both rows and their raw bodies. Also start an older build against the upgraded file and read
the rejection message.

## File changes

| File | Change |
|------|--------|
| `packages/rhd_ai_proxy/src/logging/schema.rs` | v3 DDL, upgrade path, tests |
| `packages/rhd_ai_proxy/src/logging/db.rs` | `pub(super) conn`, message of `IncompatibleSchema` |
| `packages/rhd_ai_proxy/src/logging/decisions.rs` | New: Decisions logging |
| `packages/rhd_ai_proxy/src/logging/mod.rs` | Module + re-exports |
| `packages/rhd_ai_proxy/src/proxy/decisions.rs` | Start logging on arrival, thread the log |
| `packages/rhd_ai_proxy/src/proxy/decisions/reply.rs` | `async respond` / `reject`, final write |
| `packages/rhd_ai_proxy/tests/decisions_support/mod.rs` | `spawn_proxy_with_logging` |
| `packages/rhd_ai_proxy/tests/decisions_logging_tests.rs` | New: E2E logging tests |
| `packages/rhd_ai_proxy/README.md`, `proxy.example.yaml` | Docs |
| `frontend-proxy/src/server/db.ts` | Version 3, direction-aware error |
| `frontend-proxy/src/server/fixture.ts` | v3 DDL, `seedDecision` |
| `frontend-proxy/src/server/queries.ts` | `listDecisions`, `getDecisionDetail` |
| `frontend-proxy/src/server/routes.ts` | Two routes |
| `frontend-proxy/src/server/decisions.test.ts` | New: query + HTTP tests |
| `frontend-proxy/src/server/server.test.ts` | Guard tests adjusted |
| `frontend-proxy/src/lib/api/schemas.ts` | Three schemas |
| `frontend-proxy/src/lib/api/{ProxyLogsApi,proxyLogsApiImpl}.ts` | Two calls |
| `frontend-proxy/src/stores/ProxyLogsStore.ts` | View + decisions state and flows |
| `frontend-proxy/src/stores/ProxyLogsStoreDecisions.test.ts` | New |
| `frontend-proxy/src/lib/components/{ViewerTabs,DecisionsView,DecisionDetailView}.svelte` + harnesses + tests | New |
| `frontend-proxy/src/App.svelte` | Tabs and view switch |
| `frontend-proxy/README.md`, `memory/*.md` | Docs |

Not changed: `logging/{capture,chat_match,classify,messages,sse}.rs`, `proxy/mod.rs`,
`proxy/upstream.rs`, `timing.rs`, `config.rs` (no new configuration: the table shares
`proxy.logging`).

## Risks

- **Awaited writes on a latency-sensitive path.** Logging adds two SQLite commits per decisions
  request (arrival and reply). Completions logging already pays this, but decisions are short.
  Off unless `proxy.logging` is set; `db_record_ms` in the timing summary shows the arrival cost.
- **An older build after the upgrade.** A v2 binary refuses the upgraded v3 file. Its message now
  says a newer database needs a newer proxy instead of advising deletion.
- **Large `state` values.** A `state` with inline media is stored twice (projection + raw body)
  and shipped in the list payload. Acceptable for a debug database; truncating media parts in the
  list is a follow-up if it bites.
- **Unbounded list.** No paging, like the rest of the viewer. A cap or paging is a follow-up.
- **Fixture drift.** The duplicated DDL gains a table; the provenance comment points at
  `schema.rs` as before.
- **In-flight rows after a crash** stay `status NULL` (⏳) forever — the existing completions
  caveat, now for a table where every row is visible.
- **`db.rs` stays over the 400-line limit** (441 → ~447, pre-existing). Extracting its test module
  into `db_tests.rs` is a separate cleanup.

## Non-goals

- Per-provider attempt outcomes in the database or the UI.
- Pairing each question with its answer, probability bars, or anything beyond pretty JSON.
- Paging, filtering, auto-refresh.
- A schema change to any existing table.

## Success criteria

- With `logging` and `decisions` both on, every decisions request leaves exactly one completed
  row with state, questions, answers, the answering provider and the raw bodies; rejected requests
  leave a row with 0 attempts; an in-flight request is visible with `status NULL`.
- Completions logging is byte-for-byte unchanged, and each kind of request stays out of the
  other's tables.
- A v2 database opens as v3 with its chats intact; v1 and newer files are still rejected.
- The viewer's Decisions tab lists the rows newest first with the three columns and shows the raw
  bodies on click; the Chats tab behaves as before; Refresh covers both.
- All suites pass; no new file is over 400 lines.
