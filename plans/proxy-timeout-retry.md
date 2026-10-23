# Proxy Upstream Timeout & Transparent Retry Plan

## Goal

Add an opt-in (disabled by default) upstream response timeout with transparent
retry to `rhd_ai_proxy`: when a completions request receives no response
headers from the AI provider within N seconds, abort the in-flight upstream
request and resend it. The client sees one clean exchange — it never learns a
retry happened.

## Decisions made with the user

1. **Triggers**: no response headers within N seconds **or** transport error
   from `send()` (connection refused / reset / TLS failure). HTTP error
   responses (4xx/5xx received from the provider) are **not** retried — they
   pass through to the client untouched, as today.
2. **Attempt limit**: `maxAttempts` is optional inside the `retry` section and
   defaults to `3` (total attempts including the original). `maxAttempts: 1`
   means "timeout → immediate terminal response, no retry".
3. **Path gating**: the whole mechanism (timeout + retry) applies **only to
   completions paths** (via the existing `is_completions_path`). All other
   paths (`GET /v1/models`, embeddings, anything else the catch-all forwards)
   keep today's behavior exactly: no timeout, no retry, wait forever.
4. **Mid-stream stalls** (headers sent, chunks flowing, then silence) are
   explicitly out of scope — they cannot be retried transparently once bytes
   have reached the client.
5. **Disabled by default**: `retry` section absent ⇒ behavior identical to
   today (strict parsing means existing configs are unaffected).

## Why transparent retry is safe here

- The request body is fully buffered before forwarding
  (`axum::body::to_bytes`, 50 MB cap) — the request is replayable from memory
  at zero I/O cost.
- `handle_proxy` does not return a `Response` to axum until upstream response
  headers arrive. While we wait on the provider, the client has received
  **nothing** — no status, no headers, no bytes. Aborting and resending is
  invisible; the client only perceives accumulated latency.
- Neither `rhd_ai_proxy` nor `rhd_ai_client` set any reqwest timeout today
  (`Client::new()` everywhere) — no client-side timeout can fire mid-retry.
- Dropping a timed-out `send()` future cancels the in-flight request; reqwest
  aborts the connection (mid-response connections never return to the pool).
  No leaked resources, no cross-attempt interference.

## Configuration

```yaml
proxy:
  port: 1234
  target:
    path: https://example.org/raw/openrouter/v1
  # Optional: abort + transparently retry completions requests when the
  # provider sends no response headers within responseTimeoutSecs.
  retry:
    responseTimeoutSecs: 120
    maxAttempts: 3            # optional, default 3, minimum 1
```

```rust
// config.rs — camelCase, deny_unknown_fields, like every other section
#[serde(default)]
pub retry: Option<Retry>,          // on Proxy

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Retry {
    pub response_timeout_secs: u64,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,         // default_max_attempts() -> 3
}
```

Validation in `Config::from_yaml` (new `ConfigError::InvalidRetry` variant
naming the field and constraint):

- `responseTimeoutSecs >= 1`
- `maxAttempts >= 1`

Resolved runtime form stored in `ProxyState`:

```rust
struct RetryPolicy {
    response_timeout: Duration,
    max_attempts: u32,
}
// ProxyState gains: retry: Option<RetryPolicy>
```

## Execution flow

```mermaid
sequenceDiagram
    participant C as Client
    participant P as Proxy
    participant U as AI provider

    C->>P: POST /v1/chat/completions
    Note over P: body buffered, logging row written once
    P->>U: attempt 1 of 3
    U-->>P: silence for N seconds
    Note over P: tokio timeout fires, send future dropped
    P->>U: attempt 2 of 3, fresh request, same bytes
    U-->>P: 200 OK + headers
    U-->>P: SSE chunks
    P-->>C: 200 + streamed body, one clean exchange
```

Terminal failures after the last attempt:

| Cause | Status | Body |
|---|---|---|
| Every attempt timed out | `504 Gateway Timeout` | `upstream response timeout after N attempts (Xs each)` |
| Every attempt failed with transport error | `502 Bad Gateway` | today's message + attempt count |

Retry semantics summary:

| Upstream outcome | Retried? |
|---|---|
| No response headers within N s | yes |
| Transport error from `send()` | yes |
| HTTP response received (any status, incl. 429/5xx) | no — piped through as today |
| Non-completions path | never (no timeout either) |

No backoff between attempts: single-user proxy, attempt cap ≤ a handful;
immediate retry keeps latency low. Accepted simplicity, documented here.

## Implementation steps

### 1. Config (`src/config.rs`)

- `Retry` struct + `Proxy.retry: Option<Retry>` + `default_max_attempts()`.
- Range validation in `from_yaml` → `ConfigError::InvalidRetry { detail: String }`.
- Unit tests: full section parses; `maxAttempts` defaults to 3 when omitted;
  absent section → `None`; unknown field in `retry` rejected (strict parsing);
  `responseTimeoutSecs: 0` rejected; `maxAttempts: 0` rejected.

### 2. Retry loop (`src/proxy.rs`)

Restructure `handle_proxy`'s forwarding section:

- **Pre-collect forwardable headers once** into
  `Vec<(HeaderName, HeaderValue)>` while consuming `parts.headers` — apply the
  existing `authorization`-drop-when-api-key-set and
  `is_forwardable_request_header` filters there. Today this happens inline
  during builder construction; a per-attempt rebuild needs the saved list
  (HeaderName/HeaderValue clones are cheap Arc clones).
- New function
  `send_upstream(state, method, target_url, headers: &[(HeaderName, HeaderValue)], body: &[u8], timings) -> Result<reqwest::Response, UpstreamFailure>`
  with `enum UpstreamFailure { Timeout { attempts }, Transport(reqwest::Error, attempts) }`:
  - Per attempt: build a fresh `RequestBuilder` from the saved headers,
    `build_timed_forward_body` with a cloned body slice, then
    `tokio::time::timeout(policy.response_timeout, builder.send())`.
  - `Ok(Ok(response))` → `timings.set_attempts(attempt)`, return it.
  - `Err(_elapsed)` → `tracing::warn!(attempt, max_attempts, "upstream response timeout, retrying")`
    or `"...giving up"` on the last; then `UpstreamFailure::Timeout`.
  - `Ok(Err(err))` → same warn pattern with the error; last attempt →
    `UpstreamFailure::Transport`.
  - When retry is disabled **or** the path is not a completions path: one
    attempt, `timeout = None` (no `tokio::time::timeout` wrapper at all) —
    single code path with wire behavior identical to today.
  - `timings.mark_send_started()` per attempt (first-mark-wins keeps
    attempt 1's stamp; see timing semantics below).
- `handle_proxy` maps `UpstreamFailure`:
  - `Timeout` → `fail_logging(ctx, ...)` (when logging active) + `(StatusCode::GATEWAY_TIMEOUT, message)` response.
  - `Transport` → existing failure path, message suffixed with attempt count.
- `start_logging` still runs exactly once per client request — retries create
  no additional request rows; the DB row's `error` field carries the final
  failure (see step 6).

### 3. Attempts in timing summary (`src/timing.rs`)

- New slot `attempts: Option<u32>` + `set_attempts(u32)` (first-wins, like
  `set_ids`); `emit_summary` includes `attempts`.
- Timing semantics note (document in code comment): `send_started` /
  `response_headers` are first-mark-wins, so `provider_ttfb_ms` spans all
  attempts — the client-perceived TTFB, which is what the summary is for.
- Unit tests: `set_attempts` first-wins; summary renders the field.

### 4. E2E tests (`tests/proxy_tests.rs`)

- Harness: extend `spawn_proxy*` with a `retry: Option<Retry>` parameter;
  update **all** existing `ProxyConfig` literals (also in
  `tests/logging_tests.rs`) with `retry: None`.
- New upstream `HangingThenEchoUpstream`: an `AtomicU32` request counter;
  request number `< K` → `std::future::pending::<()>().await` (hangs forever;
  when the proxy aborts, hyper drops the handler task — the aborted attempt
  cleans up); request number `≥ K` → normal response (echo JSON or SSE,
  configurable). Assert both captured request bodies are byte-identical
  (extraBody injected on every attempt).
- Tests (use real 1-second timeouts; real I/O needs real time, cost ~1–3 s per
  test, in line with existing sleep-based tests):
  1. `retries_on_timeout_and_succeeds_transparently` — timeout 1 s, K=2 →
     client gets one `200` with correct body; upstream counter == 2.
  2. `returns_504_when_all_attempts_timeout` — always hang → `504`; upstream
     counter == `maxAttempts`; response body mentions attempts.
  3. `retries_transport_error_then_502` — target pointed at a bound-then-dropped
     listener port (connection refused) → `502`; body includes attempt count
     (validates transport retries without a flaky half-open server).
  4. `non_completions_paths_do_not_time_out` — retry configured, hanging
     upstream, `GET /v1/models` wrapped in `tokio::time::timeout(2 s, ...)`
     still pending at expiry (preserves today's behavior).
  5. `retry_disabled_waits_forever` — no `retry` section, hanging completions
     upstream → same pending assertion.
  6. `sse_streams_normally_after_retry` — test 1 shape but upstream answers
     with an SSE stream on success; assert the client receives both SSE marks
     incrementally (guards streaming through the retried exchange).

### 5. Logging integration test (`tests/logging_tests.rs`)

- Timeout exhaustion with logging enabled → the `requests` row ends with
  `status IS NULL` and `error` containing the timeout message (exercises the
  `fail_logging` path on the 504 branch).

### 6. Docs

- `packages/rhd_ai_proxy/README.md`: new "Upstream timeout & retry" section —
  semantics table from this plan (what's retried, status codes,
  completions-only gating, default off, no backoff), new log lines; update the
  "What it does" step 3 to mention `504` on timeout with retry enabled.
- `packages/rhd_ai_proxy/proxy.example.yaml`: commented-out `retry` section.
- `memory/configuration.md`: one-line mention of `proxy.retry` next to the
  existing `rhd_ai_proxy` config reference.

## File changes

| File | Change |
|---|---|
| `packages/rhd_ai_proxy/src/config.rs` | `Retry` struct, validation, `InvalidRetry` error variant, unit tests |
| `packages/rhd_ai_proxy/src/proxy.rs` | header pre-collection, `send_upstream` retry loop, `RetryPolicy` in state, 504 path |
| `packages/rhd_ai_proxy/src/timing.rs` | `attempts` slot + summary field, tests |
| `packages/rhd_ai_proxy/tests/proxy_tests.rs` | harness param, `HangingThenEchoUpstream`, 6 new tests |
| `packages/rhd_ai_proxy/tests/logging_tests.rs` | constructor updates, 1 failure-path test |
| `packages/rhd_ai_proxy/README.md` | retry section, status-code docs |
| `packages/rhd_ai_proxy/proxy.example.yaml` | commented example |
| `memory/configuration.md` | one-line reference |

## Risks

- **Double-processing**: a timeout can fire while the provider actually
  generated a response that was still in flight — the retry may double-charge
  tokens or orphan a generation. Accepted: a timeout means zero bytes
  received, the request was almost certainly never processed; worst case cost
  is tokens, not correctness.
- **Body clone per attempt**: completions bodies are KB-scale (long histories
  occasionally hundreds of KB) — clone cost is negligible against network
  round-trips.
- **Connection churn**: each aborted attempt drops one connection — irrelevant
  at human request rates.
- **`provider_ttfb_ms` semantics change** when retries happen (spans all
  attempts): documented, arguably more correct (client-perceived TTFB).
- **Zero behavior change when disabled**: existing configs parse to
  `retry: None` and take the single-attempt, no-timeout path; existing tests
  must stay green unchanged apart from constructor literals.

## Explicitly out of scope (follow-ups)

- First-token stall retry (headers received but no body chunk — would require
  delaying the header commit to the client until the first chunk).
- Mid-stream stall handling (bounded abort via reqwest `read_timeout` or
  client-connection reset).
- Retry backoff / jitter.
- Persisting attempt counts to the logging DB or surfacing them in
  frontend-proxy.

## Success criteria

- With `retry` absent from the config: all existing tests green, wire behavior
  identical to today.
- With `retry` configured and a hanging provider that recovers: the client
  receives exactly one clean response (200 + full body / stream); the upstream
  observed the request at most `maxAttempts` times, byte-identical each time.
- Timeout exhaustion → single `504` with attempts in the body; transport
  exhaustion → `502` with attempts in the body; logging DB records the failure
  with `error` set.
- Non-completions paths never time out or retry, regardless of configuration.
- `mise run test-cargo` and `mise run check-cargo` pass.
