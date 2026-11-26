# Plan: Decisions endpoint with provider fallback (`rhd_ai_proxy`)

## Context

Besides chat completions, some providers expose a **Decisions API**: the client sends
`model`, `state` and typed `questions` and gets back typed `answers` with probabilities, as
one JSON document (OpenRouter documents it as `POST /api/alpha/decisions`; compatible
"System One" endpoints take the same request). The proxy cannot serve these requests today:

- They live at paths that are not under `target.path`, so the catch-all cannot reach them.
- They have no `messages` and no `choices`, so the completions features (`extraBody`,
  timeout retry with the Continue nudge, chat logging) do not apply.
- Several providers may serve the same request, with different paths, model ids and
  response wrappers.

Goal: one client-facing endpoint that speaks the Decisions shape. With the model alias
`any` it tries the configured providers in priority order and returns the first valid
answer. With a specific model it uses that provider only, without fallback.

Decisions are small, fast, non-streaming and side-effect free, so the proxy can read a
whole upstream response before deciding whether to fail over. Nothing here is specific to
any gateway: paths, model ids, keys and wrapper keys all come from configuration.

## Settled decisions

| Decision | Choice | Source |
|---|---|---|
| Endpoint | Separate `POST` routes from `decisions.paths` (default `/decisions`) with their own handler; completions features are not involved | user |
| Providers | Ordered list `decisions.providers`; list order is the priority | user |
| `any` | `decisions.anyModel` (default `any`) runs every provider in order; first valid answer wins | user |
| Specific model | Exactly the provider listing that model; one attempt; no fallback | user |
| Unknown model | `404` JSON error listing the known models. This changes the sketch's `400`, so that `400` stays reserved for malformed bodies and unknown models match the upstream convention. Veto in review if unwanted | architect |
| Failover triggers | For `any`, every outcome that is not a valid answer, `4xx` included (a capability gap of the first provider arrives as a `400`) | discussion |
| Valid answer | `2xx` whose (unwrapped) body is a JSON object with an `answers` object | architect |
| Chain exhausted | Respond with the last `4xx` if any provider produced one, else with the last outcome: timeout to `504`, transport error to `502`, invalid `2xx` to `502` | architect |
| Attempts per provider | One; no retry on the same provider | architect |
| Body rewrite | Only the top-level `model` is replaced by the provider's model; all other fields are preserved | user |
| Response | Passed through; optional `unwrap` key; missing `id` and `provider` are filled in; header `x-ai-proxy-provider` names the provider | user |
| Errors | Shape `{"error": {"code", "message"}}`. An upstream body that already has an `error` key passes unchanged; any other body is wrapped under `error.upstream` | architect |
| Keys | A provider's `apiKey` overrides `target.apiKey`; environment variables resolve at startup | architect |
| Paths | A provider `path` starting with `/` replaces the path of the `target.path` URL (same origin, query dropped); an absolute http(s) URL is used as is | architect |
| Timeout | `decisions.responseTimeoutSecs` per attempt, default `10` | architect |
| Limits | Every attempt takes slots from the shared concurrency cap and rate limiter, like any upstream send | architect |
| Logging | Chat logging is untouched. `tracing` gets one line per request and per failed attempt; request and response bodies are never logged | architect |

## Request flow

```mermaid
flowchart TD
    A[POST on a decisions path] --> B[read body and parse model]
    B -- not a JSON object or no string model --> E400[400 JSON error]
    B -- unknown model --> E404[404 JSON error listing known models]
    B -- model is anyModel --> C1[chain is every provider in list order]
    B -- model listed by a provider --> C2[chain is that provider only]
    C1 --> D[attempt next provider]
    C2 --> D
    D --> D1[replace body model with the provider model]
    D1 --> D2[send upstream with the provider key and timeout]
    D2 --> R{outcome}
    R -- 2xx with an answers object --> S[200 answer plus provider header]
    R -- any other outcome --> N{provider left in chain}
    N -- yes --> D
    N -- no --> F[last 4xx if any else last outcome]
```

## Todos

### 1. `src/config.rs`: the `decisions` section, with tests in `src/config/decisions_tests.rs`

- `Proxy` gains `#[serde(default)] pub decisions: Option<Decisions>`.
- New structs, both with `rename_all = "camelCase"` and `deny_unknown_fields`:

  ```rust
  pub struct Decisions {
      #[serde(default = "default_decisions_paths")] // ["/decisions"]
      pub paths: Vec<String>,
      #[serde(default = "default_any_model")]       // "any"
      pub any_model: String,
      #[serde(default = "default_decisions_timeout")] // 10
      pub response_timeout_secs: u64,
      pub providers: Vec<DecisionProvider>,
  }

  pub struct DecisionProvider {
      pub name: String,          // reported in the provider header and logs
      pub model: String,         // accepted in `model`, written into the upstream body
      pub path: String,          // "/..." origin-relative, or an absolute http(s) URL
      #[serde(default)]
      pub api_key: Option<ApiKey>,
      #[serde(default)]
      pub unwrap: Option<String>, // body key holding the real payload
  }
  ```

- `impl DecisionProvider { pub fn resolve_url(&self, target: &Url) -> Result<Url, ConfigError> }`:
  a `/`-prefixed path clones `target`, then `set_path(path)`, `set_query(None)`,
  `set_fragment(None)`; anything else is parsed and checked like `Proxy::target_url`.
- `impl Decisions { fn validate(&self, target: &Url) -> Result<(), ConfigError> }`, called
  at the end of `Config::from_yaml`. Rejections:
  - `providers` or `paths` empty; a path not starting with `/`.
  - a path that `is_completions_path` matches (it would shadow the proxy's main function).
  - `responseTimeoutSecs` of `0`; empty `any_model`.
  - duplicate provider names; duplicate provider models; `any_model` equal to a model.
  - a provider `path` that `resolve_url` rejects; a provider `apiKey` whose env var is unset.
- New error: `InvalidDecisions { detail }` ("invalid decisions configuration: {detail}").
- `src/config/decisions_tests.rs` (`#[cfg(test)] mod decisions_tests;`), one test per
  rejection above, plus: defaults when omitted; unknown fields in `decisions` and in a
  provider are `Parse` errors; the section is `None` when omitted; origin-relative
  resolution replaces the path and drops the query; an absolute URL is kept as is.

### 2. `src/proxy/upstream.rs`, `src/proxy/mod.rs`, `src/timing.rs`: make the send reusable per provider

- `send_upstream` gains `api_key: Option<&str>` right after `state` and uses it instead of
  `state.api_key` when adding the `authorization` header. Behavior is otherwise unchanged.
- `handle_proxy` passes `state.api_key.as_deref()`. Its header loop moves into a new
  `pub(super) fn forwardable_headers(headers: &HeaderMap, has_api_key: bool) -> Vec<(HeaderName, HeaderValue)>`
  (same rules: drop a client `authorization` when a key is configured).
- `ProxyState` gains `decisions: Option<decisions::DecisionsState>`. `ProxyState::new`
  resolves `api_key` first and passes it to `DecisionsState::new(config.decisions.as_ref(), &target_base, api_key)`.
- `build_router` registers `axum::routing::post(decisions::handle_decisions)` for every
  configured path before the fallback. Other methods on those paths get axum's `405`.
  With no `decisions` section the router is exactly what it is today.
- `ExchangeTimings` gains `pub fn overwrite_attempts(&self, attempts: u32)`: last-wins
  variant of `set_attempts`, used once after the chain finishes. Test in `timing/timing_tests.rs`.

### 3. `src/proxy/decisions_response.rs`: pure response classification and normalization

```rust
pub(super) enum AttemptOutcome {
    Success { body: Value },
    Http { status: StatusCode, body: Value },
    Invalid,            // 2xx without a valid decisions payload
    Timeout,
    Transport(String),
}

pub(super) fn classify_upstream(status: StatusCode, raw: &[u8], unwrap: Option<&str>) -> AttemptOutcome;
pub(super) fn normalized_success(body: Value, provider: &str, id: String) -> Value;
pub(super) fn normalized_error(status: StatusCode, body: &Value) -> Value;
pub(super) fn proxy_error(status: StatusCode, message: String) -> Value;
```

- `classify_upstream`: parse the body as JSON (a non-JSON body becomes a string value on
  non-`2xx`, `Invalid` on `2xx`). When `unwrap` is set and the value is an object with that
  key, continue with the key's value. `2xx` is `Success` only if the result is an object
  with an `answers` object; otherwise `Invalid`. Non-`2xx` is `Http`.
- `normalized_success`: `id` and `provider` are inserted only when missing. `model`,
  `answers` and `usage` are never touched.
- `normalized_error`: unchanged when the body is an object with an `error` key; otherwise
  `{"error": {"code": <status>, "message": <canonical reason>, "upstream": <body>}}`.
- `proxy_error`: `{"error": {"code": <status>, "message": <message>}}`.
- Unit tests in this file: every branch above, including a missing `unwrap` key on a `2xx`
  (`Invalid`) and on an error (body kept as is).

### 4. `src/proxy/decisions.rs`: the handler and the provider chain

- `DecisionsState { paths, any_model, response_timeout, providers: Vec<DecisionProviderState> }`
  with `new(config: &Decisions, target: &Url, default_api_key: Option<String>) -> Result<Self, ConfigError>`.
  Each `DecisionProviderState { name, model, url, api_key, unwrap }` resolves its URL and
  key here; a provider without its own key inherits `default_api_key`.
- `pub(super) async fn handle_decisions(State(state): State<Arc<ProxyState>>, request: Request) -> Response`:
  1. Start `ExchangeTimings`. Read the body with the existing `MAX_REQUEST_BODY_BYTES`.
  2. The body must be a JSON object with a string `model`, else `400`.
  3. Resolve the chain: `model == any_model` gives every provider in order; a model listed
     by a provider gives that one; anything else is `404` with the known models in the
     message. Both early exits call `timings.emit_summary()` before returning.
  4. For each provider, one attempt:
     - Body: clone the parsed request, set top-level `model` to the provider's model, serialize.
     - Headers: `forwardable_headers(&parts.headers, provider.api_key.is_some())`.
     - `send_upstream(&state, provider.api_key.as_deref(), Method::POST, provider.url.clone(), &headers, &body, policy, &timings)`
       with `RetryPolicy { response_timeout, max_attempts: 1, continue_on_retry: false }`.
       The existing send loop then provides admission, the timeout and the `rateLimit`
       backoff with no code changes.
     - `Ok(upstream)`: `mark_response_headers`, keep status and the forwardable response
       headers, read the whole body through `into_body_stream()` with a new
       `MAX_DECISIONS_RESPONSE_BYTES` (8 MiB), `mark_stream_done`. A stream error or an
       oversized body is a failed attempt (`Transport` / `Invalid`).
     - Classify with `classify_upstream`. `Success` ends the request. Remember the last
       `4xx` seen. Log `decisions attempt failed` (warn) with provider, outcome and
       `elapsed_ms`.
  5. When the chain is exhausted, respond with the remembered `4xx`, else with the last
     outcome: `Http` keeps its status with `normalized_error`; `Invalid` is `502`; `Timeout`
     is `504`; `Transport` is `502`.
  6. Every response carries `x-ai-proxy-attempts`; a success also carries
     `x-ai-proxy-provider`. Before returning: `timings.overwrite_attempts(n)` and
     `timings.emit_summary()`.
- Generated `id`: `dec-` plus a nanosecond timestamp from `chrono` and a process-wide
  atomic counter. No new dependency.
- Logging at `info`: `decisions request` at start (model, mode `any` or `specific`, chain)
  and `decisions request served` or `decisions request failed` at the end (provider,
  attempts, `elapsed_ms`). Never log bodies.

### 5. `tests/decisions_tests.rs`: integration tests against local scripted upstreams

Harness: an axum upstream with handlers per path (`/ok`, `/fail400`, `/fail429`,
`/fail503`, `/hang`, `/invalid`, `/envelope`, `/envelope-error`, `/echo-auth`), capturing
received requests. An unreachable provider is a listener that is bound and dropped. Keep
new test files under 400 lines; split into a second file if needed.

Routing and fallback with `any`:
- First provider answers: only it is called; upstream body carries its model, not `any`;
  response keeps the upstream `id` and `provider`; both headers are set.
- Falls back on `503`, on `400`, on `429` (no `rateLimit` configured), on a hung first
  provider (timeout of 1 s), on an unreachable first provider, and on a `2xx` without `answers`.
- Every provider fails with `5xx`, then the last with `400`: the client gets that `400`
  body and `x-ai-proxy-attempts: 2`.
- Every provider times out: `504` JSON error. Every provider unreachable: `502`.

Specific model:
- Uses only its provider, whichever position it has in the list.
- A `503` is returned unchanged, with the upstream error body; the other provider is not called.
- A timeout returns `504` without fallback.

Request validation and contract:
- Unknown model: `404` naming the known models, no upstream request.
- Non-JSON body, JSON array, missing `model`, non-string `model`: `400` each, no upstream request.
- Enveloped provider (`unwrap: response`): success is unwrapped and gets `id` and `provider`;
  its `400` `{"response": {"detail": "..."}}` becomes
  `{"error": {"code": 400, "message": "Bad Request", "upstream": {"detail": "..."}}}`.
- A provider `apiKey` replaces the target key for that provider only.
- An origin-relative provider `path` reaches the upstream at that path.
- Extra request fields (`session_id`, `user`) reach the upstream; only `model` is replaced.
- Every configured path serves the endpoint; `GET` on it returns `405`.
- With a `decisions` section present, `POST /v1/chat/completions` still goes through the
  catch-all to the target.

### 6. Existing tests: new field on `ProxyConfig`

Add `decisions: None` to the struct literals in `tests/proxy_tests.rs`,
`tests/retry_tests.rs`, `tests/queue_tests.rs`, `tests/backoff_tests.rs`,
`tests/logging_tests.rs`. No assertion changes.

### 7. Docs: `README.md`, `proxy.example.yaml`, crate doc

- README "What it does": one bullet for the optional decisions endpoint.
- README "Configuration": the `decisions` block and its rules.
- New section "Decisions endpoint" before "Usage": what the shape is, the routing table
  (`any`, listed model, unknown model), the failure table (outcome by mode), response
  normalization and the two headers, the error shape, and the limits (shared slots, timeout
  per attempt, worst case = timeout times providers). State plainly that a fallback can
  change the answering model, so scores are not comparable across fallbacks.
- README "Logging": the new `decisions ...` lines.
- README "Development": extend the test-coverage paragraph.
- `proxy.example.yaml`: a commented `decisions` block.
- `src/lib.rs` crate doc and the clap `about` in `src/main.rs`: mention the decisions endpoint.
- Examples in all of these use placeholder hosts and models only.

### 8. Memory: `memory/configuration.md`, `memory/MEMORY.md`

- `configuration.md`, "AI Proxy": add the `decisions` section (fields, defaults,
  validation, routing, failure rule, headers) next to the existing `retry` and limits text.
- `MEMORY.md`: extend the one-line description of `rhd_ai_proxy`.

### 9. Smoke test outside the repo

Build the release binary, add a `decisions` section to the proxy config in use, restart the
proxy, and send one request with `any` and one with a specific model. Check the answer, the
two headers, and the `decisions ...` tracing lines.

## Non-goals

- No retry on the same provider and no cooldown or circuit breaker after a failure.
- No per-provider rate limits; the existing limits stay shared.
- No recording of decisions in the chat logging database.
- No fallback for chat completions.
- No alias other than `anyModel`, and no client-visible indication inside the JSON body.

## Risks

- `send_upstream` is the hot path for completions. The change there is one parameter; the
  existing retry, backoff and queue suites guard it.
- A failing first provider costs every `any` request its failure latency, up to the full
  timeout. It shows up as `decisions attempt failed` warnings; the cooldown is the follow-up.
- Scores differ between providers. With `any` the numbers depend on which provider answered,
  which is why the provider header exists and the README says to pin a model when numbers matter.

## Verification

```sh
cargo test -p rhd_ai_proxy
cargo clippy -p rhd_ai_proxy --all-targets
mise run check-cargo
mise run check-large-files-backend
```

All existing suites pass unchanged apart from the new struct field; the new unit and
integration tests pass; no file in `packages/rhd_ai_proxy` crosses the large-file check.
