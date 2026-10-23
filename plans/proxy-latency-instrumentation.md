# Proxy Latency Instrumentation Plan

## Goal

Make `rhd_ai_proxy` report where time goes in every proxied request, so it is
immediately visible from logs whether latency comes from the client upload, the
proxy's own SQLite logging, the request transform, the upload to the provider,
or the provider itself (time-to-first-byte and stream duration).

Decisions already made with the user:

- **Output**: one `INFO` summary line per request with all phase durations +
  `DEBUG` milestone lines at each phase boundary (enable via
  `RUST_LOG=rhd_ai_proxy=debug` during tuning sessions).
- **Persistence**: tracing logs only. No schema change, no new config knob.

## Current flow and what is invisible

Request lifecycle in `packages/rhd_ai_proxy/src/proxy.rs::handle_proxy` today:

1. `incoming request` logged (t0).
2. `axum::body::to_bytes` — full client body read (client → proxy upload). *Not measured.*
3. `start_logging(...)` — **awaited inline before forwarding**. Includes a full
   JSON parse of the body, `spawn_blocking` scheduling, and
   `LoggingDb::record_request` (blake3 prefix-hash chain over every message,
   classification queries, request + raw-blob inserts, load-all-stored-messages
   diff-append). *Not measured.* This is O(history length) work on the critical
   path — chat 363 is at seq ~350.
4. `inject_extra_body` — second full JSON parse + serialize. *Not measured.*
5. `builder.body(...).send().await` — uploads the request and resolves when
   response **headers** arrive. Only the combined upload+TTFB is visible today
   (gap between the two existing INFO lines).
6. `capture_body` spawned task relays the stream; on stream end
   `finish_logging` → `complete_request` DB write. Total duration is persisted
   as `duration_ms`, but the response-write cost and stream boundaries are not
   logged.

So today, the gap between `incoming request` and `upstream responded` mixes
five different things. This plan splits them.

## Measurement design

All durations are relative offsets; one shared `ExchangeTimings` instance per
request (created in `handle_proxy`, cheap: a `Mutex` of `Option<Instant>` slots).

| Summary field | Meaning | From → To |
|---|---|---|
| `client_body_ms` | client uploading request body to proxy | t0 → `to_bytes` done |
| `db_record_ms` | inline pre-forward logging (parse + classify + SQLite tx) | t0-ish → `start_logging` returns |
| `transform_ms` | `inject_extra_body` (JSON parse/inject/serialize) | around the call |
| `upstream_upload_ms` | handing request body to the upstream connection (includes connect/TLS on pool miss) | `send()` called → wrapped body stream consumed |
| `provider_ttfb_ms` | request sent → first byte of provider response (headers) | `send()` called → `send()` resolves |
| `first_chunk_ms` | response headers → first body chunk (SSE first event) | in capture task |
| `stream_ms` | response headers → stream end | in capture task |
| `db_persist_ms` | response persistence (`complete_request`) | stream end → write returns |
| `total_ms` | whole exchange through DB persist | t0 → summary emission |

Notes:

- `provider_ttfb_ms − upstream_upload_ms` = provider think-time after receiving
  the request (the "is it the provider?" number).
- The DB `duration_ms` column semantics stay unchanged (t0 → `finish_logging`
  entry); this plan adds log output only.
- DEBUG milestones: one line per boundary (`phase=... elapsed_ms=... since t0`),
  emitted from the timing module so call sites stay clean.

```mermaid
sequenceDiagram
    participant C as Client
    participant P as Proxy handle_proxy
    participant DB as LoggingDb sqlite
    participant U as Provider

    C->>P: POST /chat/completions
    Note over P: t0 incoming request
    C->>P: body upload (to_bytes)
    Note over P: mark body_read
    P->>DB: record_request inline await
    Note over P: mark db_record
    Note over P: inject_extra_body, mark transform
    P->>U: send() starts, mark send_started
    Note over U: body handed to socket, mark upload_done
    Note over U: provider thinks, generates
    U-->>P: response headers, send() resolves
    Note over P: mark response_headers + ttfb_ms in upstream responded line
    U-->>P: first body chunk, mark first_chunk
    U-->>P: stream end, mark stream_done
    P->>DB: complete_request, mark db_persist
    Note over P: INFO exchange timing summary
    P-->>C: streamed response relayed throughout
```

## Implementation steps

### 1. New module `packages/rhd_ai_proxy/src/timing.rs`

- `ExchangeTimings` struct: `Mutex<TimingSlots>` where slots are
  `Option<Instant>` for each boundary above, plus `request_id: Option<i64>`,
  `chat_id: Option<i64>` (filled once the logging outcome exists).
- `ExchangeTimings::start() -> Arc<Self>` records t0.
- `mark_body_read()`, `mark_db_record()`, `mark_transform()`,
  `mark_send_started()`, `mark_upload_done()`, `mark_response_headers()`,
  `mark_first_chunk()`, `mark_stream_done()`, `mark_db_persist()`,
  `set_ids(request_id, chat_id)`. Each mark emits the DEBUG milestone line.
- `ttfb_elapsed(&self) -> Option<f64>` — used to enrich the existing
  `upstream responded` INFO line.
- `summary_durations() -> SummaryDurations` — plain struct of `Option<f64>`
  (ms, microsecond precision); pure and unit-testable.
- `emit_summary(&self)` — one `tracing::info!` with all summary fields
  (`Option<f64>` renders as a value or `None`; missing phases stay `None`
  instead of blocking, so failure paths still summarize). Emits even when slots
  are partially filled (e.g. upstream connect failure: no headers/stream marks).
- Register `pub mod timing;` in `lib.rs`.

### 2. Instrument `handle_proxy` (`src/proxy.rs`)

- Create `let timings = ExchangeTimings::start();` at the top.
- Mark after `to_bytes` (body_read), after `start_logging(...).await`
  (db_record), after `inject_extra_body` (transform), right before `.send()`
  (send_started), after `send()` resolves (response_headers).
- Extend the existing INFO line:
  `tracing::info!(status = %upstream.status(), ttfb_ms, "upstream responded")`.
- Pass `timings` clone into `start_logging` and `pipe_upstream_response`.
- On the upstream-failure path, `fail_logging` (see step 5) emits the summary.

### 3. Request-upload instrumentation (the "provider fully received request" hook)

reqwest has no upload-progress callback, so hook the body stream itself:

- In `handle_proxy`, when `outcome.body` is non-empty: build the upstream body
  as `reqwest::Body::wrap_stream(stream::once(...))` where the stream yields the
  single `Bytes` chunk and calls `timings.mark_upload_done()` at yield time.
  Single-chunk body ⇒ yield time ≈ bytes handed to the socket.
- Set an explicit `content-length` header equal to `body.len()` on the builder
  (the header filter already drops the client's original content-length).
  Without it, an unknown-length stream forces chunked transfer-encoding — a
  protocol-visible change we avoid; with it, behavior matches today exactly
  (identity framing, exact known length).
- Empty bodies (GET `/v1/models` etc.) skip wrapping — nothing to time.
- The `send→upload_done` window therefore includes connection establishment
  when the pool has no live connection (connect + TLS) — a feature: pool-miss
  cost becomes visible.

**Risk note**: this is the only behavior-adjacent change in the plan. It is
guarded by the existing echo-upstream e2e tests (they assert the upstream
receives the exact JSON body and headers) plus a new large-body test.

### 4. Response-stream instrumentation (`src/proxy.rs` / `src/logging/capture.rs`)

- Generalize `capture_body` to accept `Option<LoggingContext>` plus the
  `Arc<ExchangeTimings>` and become the single relay path in
  `pipe_upstream_response` (today the no-logging path uses a bare
  `Body::from_stream`). The tee task marks `first_chunk` on the first `Ok`
  chunk and `stream_done` after the loop ends — for both logging and
  non-logging traffic.
- `LoggingContext` gains a `timings: Arc<ExchangeTimings>` field so
  `finish_logging` can finish the story; `start_logging` fills ids via
  `timings.set_ids(...)` (its `started: Instant` parameter is replaced by the
  timings handle; update the two unit tests in `capture.rs` accordingly —
  `logging_tests.rs` goes through HTTP and is unaffected).

### 5. Summary emission + DB-persist mark (`src/logging/capture.rs`)

- In `finish_logging`, after the `complete_request` result (success or logged
  failure): `timings.mark_db_persist(); timings.emit_summary();`.
- `fail_logging` routes through `finish_logging`, so upstream connect failures
  also produce a summary (headers/stream/db slots remain `None`).

### 6. DB write split (`src/logging/db.rs`)

- `record_request` and `complete_request`: measure lock acquisition
  (`lock_wait_ms` — waiting on the shared `Mutex<Connection>`) and the
  transaction (`tx_ms`) separately, emit
  `tracing::debug!(op = "record"|"complete", lock_wait_ms, tx_ms, request_id, "logging db write")`.
- DEBUG level: the INFO summary already carries the totals (`db_record_ms`,
  `db_persist_ms`); this split answers *why* a write is slow (contention vs
  the write itself). `db_record_ms − lock − tx` = candidate parse + prefix
  hashing + blocking-pool scheduling.

### 7. Tests

- `timing.rs` unit tests: duration computation from injected `Instant`s; marks
  idempotence (first wins); `summary_durations` with partial slots;
  `emit_summary` does not panic on the failure-path shape.
- `proxy_tests.rs`: add one large-body (~1 MB JSON) echo test asserting the
  upstream receives the body byte-identical (guards the wrapped-body change).
  All existing tests must stay green — they already cover body integrity,
  header handling, SSE incremental streaming, and error paths.
- `capture.rs` tests: adapt to the new `start_logging` signature.
- Validate with `mise run test-cargo` and `mise run check-cargo`.

## Resulting log picture (default INFO)

```
INFO incoming request method=POST path=/chat/completions
INFO upstream responded status=200 OK ttfb_ms=2381.4
INFO exchange timing request_id=1234 chat_id=363 client_body_ms=2.1 db_record_ms=48.7 \
     transform_ms=11.2 upstream_upload_ms=190.3 provider_ttfb_ms=2381.4 \
     first_chunk_ms=2140.2 stream_ms=18310.9 db_persist_ms=9.8 total_ms=20895.1
```

With `RUST_LOG=rhd_ai_proxy=debug`, additionally one milestone line per phase
boundary plus the `logging db write` lock/tx split — enough to attribute any
multi-second gap to client upload, proxy logging, transform, connection setup,
upload, provider TTFB, streaming, or response persistence.

## Explicitly out of scope (follow-ups once data exists)

- Moving `start_logging` off the critical path (e.g. forwarding first,
  recording concurrently) — a behavior change; decide after measurements show
  its real cost.
- Persisting per-phase durations to the `requests` table + frontend-proxy
  viewer (schema v3).
- Any optimization of `prefix_hashes` / `append_history` O(history) work.

## Success criteria

- Every proxied request produces exactly one `exchange timing` INFO line with
  all applicable phase durations; failure paths (upstream connect error) still
  produce one.
- `upstream responded` line shows `ttfb_ms`.
- No change in forwarded bytes/headers semantics (echo + SSE + error e2e tests
  green), no schema change, no new configuration.
- `mise run test-cargo` and `mise run check-cargo` pass.
