# Plan: `Continue`-message nudge on timeout retries (`rhd_ai_proxy`)

## Context

The proxy's retry mechanism (`proxy.retry`) resends completions requests byte-identically when
no response headers arrive within `responseTimeoutSecs`. Observation: byte-identical resends
tend to stall again — consistent with hash-keyed routing/prompt-caching upstream routing each
retry straight back to the same stuck path.

Idea: on **timeout retries**, append a synthetic user message to the body sent upstream:

- attempt 2 → `"Continue"`
- attempt 3 → `"Continue "` (one trailing space)
- attempt N → `"Continue"` + (N−2) trailing spaces

Each retry body is byte-distinct (cache-bust) while semantically near-noop for the model. The
nudge must **never appear in the logging database** — not in `raw.request_body`, not in
`messages`, not in `prefix_hashes` — and must not disturb chat classification.

This requires no logging/schema changes: `start_logging` runs once per client request on the
original body before any transform, so retries never re-enter it. The injection must live in
`send_upstream`, per attempt.

## Settled decisions

| Decision | Choice | Source |
|---|---|---|
| Activation | `retry.continueOnRetry` flag, **default `true`** (opt-out) | user |
| Failure scope | **Timeout retries only**; transport-error retries resend verbatim (provider never saw the body) | user |
| Stacking | Never — every attempt derives from the original (post-`extraBody`) body; exactly one synthetic message | discussion |
| `tool_calls` tail | Skip the nudge when the last message has non-empty `tool_calls` — strict providers reject a user message after unanswered tool calls | discussion |
| Non-messages bodies | Bodies without a non-empty `messages` array (legacy `/completions` `prompt` bodies, unparseable JSON) resend verbatim — the nudge is a no-op, never an error | discussion |
| Logging | Zero changes; invisibility guaranteed by existing ordering and asserted by a new test | discussion |

Space-count basis is the **attempt number** (not the timeout count): attempt N always maps to
a unique content, so bodies stay distinct across an exchange even with interleaved
timeout/transport failures.

## Attempt flow

```mermaid
flowchart TD
    A[send_upstream attempt N] --> B{previous attempt<br/>timed out and<br/>continueOnRetry}
    B -- yes --> C[append_continue_message<br/>body plus Continue with N-2 spaces]
    B -- no --> D[resend body verbatim]
    C --> E[send upstream]
    D --> E
    E -- headers in time --> F[pipe response to client]
    E -- timeout --> G[abort, flag = timeout, next attempt]
    E -- transport error --> H[flag = transport, next attempt]
    G --> A
    H --> A
```

## Todos

### 1. `src/transform.rs` — `append_continue_message` + unit tests

Add a pure body transform next to `inject_extra_body`:

```rust
/// Appends the retry "Continue" nudge for a timeout-retry attempt.
/// Returns the original bytes unchanged when the nudge does not apply.
pub fn append_continue_message(body: &[u8], attempt: u32) -> Vec<u8>
```

Behavior:
- `attempt < 2` → unchanged (never nudges the original request).
- Parse body as a JSON **object**; on any parse failure → unchanged.
- `messages` must be a **non-empty array**; otherwise → unchanged (covers legacy
  `/completions` `prompt` bodies and non-chat JSON).
- If the **last** message has a non-empty `tool_calls` array → unchanged (guard against
  user-after-unanswered-tool-calls rejections). Empty or absent `tool_calls` is fine.
- Append `{"role": "user", "content": "Continue" + " ".repeat(attempt - 2)}` to `messages`.
- Re-serialize; on serialization failure → unchanged. (Key reordering under `serde_json` is
  acceptable — distinctness is the goal; `inject_extra_body` already re-serializes the same way.)

Unit tests (in the existing `mod tests`): attempt 2 appends `Continue`; attempt 3 appends
`Continue ` (and attempt 4 two spaces); derived-from-original (attempt 3 result contains
exactly one appended message); preserves all other top-level fields (`model`, `stream`,
`temperature`, injected `provider`); unchanged cases — attempt 1, invalid JSON, JSON array,
missing/empty/non-array `messages`, last message with non-empty `tool_calls`, last message
with empty `tool_calls` **is** nudged.

### 2. `src/config.rs` — `continueOnRetry` field

- `Retry` struct: `#[serde(default = "default_continue_on_retry")] pub continue_on_retry: bool`
  with `fn default_continue_on_retry() -> bool { true }` (camelCase rename already handled by
  the struct's `rename_all`). No new validation (bool).
- `config_tests.rs`: `continueOnRetry` defaults to `true` when omitted; explicit `false`
  parses; the `deny_unknown_fields` behavior stays intact.

### 3. `src/proxy.rs` — wire the nudge into `send_upstream` (timeout-only)

- `RetryPolicy` gains `continue_on_retry: bool`; `ProxyState::new` populates it from config.
- In the `send_upstream` loop, track why the previous attempt aborted:
  `let mut last_attempt_timed_out = false;` set to `true` in the timeout branch, `false` in
  the transport-error branch.
- Per attempt, replace `body.to_vec()` with:

  ```rust
  let attempt_body = if continue_on_retry && last_attempt_timed_out {
      let nudged = append_continue_message(body, attempt);
      if nudged != body {  // or compare lengths / a returned flag — implementer's choice, keep it cheap
          tracing::debug!(attempt, "appending continue nudge to retry attempt");
      }
      nudged
  } else {
      body.to_vec()
  };
  ```

  (No message content in the log line. If the cheap equality check is undesirable, drop the
  guard and log unconditionally in that branch — `append_continue_message` already no-ops
  silently when it does not apply.)
- `build_timed_forward_body(builder, attempt_body, timings)` otherwise unchanged.
- Timing/logging code paths need **no changes**.

### 4. `tests/retry_tests.rs` — update existing + new integration tests

- Update `retry_config` helper (or add `retry_config_with(timeout, attempts, continue_on_retry)`)
  for the new `Retry` field; default constructions in tests use `continue_on_retry: true`
  unless a test targets the opt-out.
- `retries_on_timeout_and_succeeds_transparently` — with the default-on flag, attempt 2's body
  now **contains the appended `Continue` message**: parse both captured bodies as JSON, assert
  attempt 1 has the original messages, attempt 2 has one extra trailing
  `{"role": "user", "content": "Continue"}` and all other fields equal.
- New `continue_on_retry_false_resends_byte_identical` — same hang-1 setup with
  `continueOnRetry: false`; assert captured bodies byte-identical (preserves the old guarantee).
- New `retry_attempts_get_distinct_continue_suffixes` — hang 2, `maxAttempts: 3`: attempt 2
  ends with `Continue`, attempt 3 with `Continue ` (one trailing space), and attempt 3 has
  exactly **one** appended message (never stacked).
- New `continue_nudge_skipped_for_tool_calls_tail` — history ending in an assistant message
  with non-empty `tool_calls`, hang 1: attempt 2 body byte-identical to attempt 1.
- New `continue_nudge_skipped_for_prompt_bodies` — `POST /v1/completions` with a
  `{"model": ..., "prompt": "Hello"}` body, hang 1: attempt 2 body byte-identical (legacy
  completions path retries verbatim).
- `returns_504_when_all_attempts_timeout`, `retries_transport_error_then_502`,
  `non_completions_paths_do_not_time_out`, `retry_disabled_waits_forever` — no body assertions;
  only update struct construction. Transport-error retries being verbatim is inherently
  unobservable with a dead upstream (nothing captures bodies); the timeout-only gating is
  covered by the unit tests in todo 1 plus the default-on integration tests here.
- `sse_streams_normally_after_retry` — keep the streaming assertions; update the final body
  assertion to expect the nudged attempt-2 body (parse as JSON, check the appended message).

### 5. `tests/logging_tests.rs` — nudge invisibility test

New `continue_nudge_never_logged` (follow the harness pattern of
`records_timeout_exhaustion_failure`, which already combines retry + logging):
- Retry enabled (default `continueOnRetry`), upstream hangs on attempt 1 then answers JSON.
- Assert: `raw.request_body` equals the client-sent original (no `Continue` anywhere);
  `messages` rows for the chat = original history + assembled response, nothing extra;
  `requests` has exactly one row for the exchange.
- Follow-up POST with the history extended by the assistant reply + a new user message
  classifies as a **continuation** of the same chat (frontier chain unaffected by the nudge).

### 6. Docs — `README.md` + `proxy.example.yaml`

README:
- Configuration section: document `continueOnRetry` (default `true`; set `false` to restore
  byte-identical resends).
- "Upstream timeout & retry" section: replace the "Retries are immediate (no backoff)" and
  byte-identical claims — timeout retries append the `Continue` nudge with per-attempt
  trailing spaces (never stacked, skipped for `tool_calls` tails and non-`messages` bodies,
  verbatim after transport errors and when `continueOnRetry: false`); the client still sees a
  single clean exchange.
- Extend the "Retries are invisible in the logging database" bullet: the nudge is never
  recorded — `raw.request_body`, `messages`, and `prefix_hashes` always reflect the original
  client request.
- Update the Development test-coverage blurb ("byte-identical resends" → nudge behavior +
  opt-out verbatim path + logging invisibility).

`proxy.example.yaml`: add `continueOnRetry: true` (with a one-line comment) inside the
commented `retry` block.

## Non-goals

- No client-visible retry indications (no SSE comments, no injected visible content).
- No changes to the logging schema, classification, or timing code.
- No backoff/jitter between retries.
- No nudge on the original attempt (attempt 1 is always untouched).

## Verification

```sh
cargo test -p rhd_ai_proxy
```

All existing suites (`proxy_tests`, `logging_tests`, `retry_tests`, unit tests) pass with the
updated assertions; `cargo clippy -p rhd_ai_proxy` stays clean.
