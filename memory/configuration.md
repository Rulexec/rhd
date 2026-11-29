# Configuration

Implementation view of configuration handling. For the product-view of config files see [features/configuration.md](features/configuration.md).

There is no global `rhd.yaml` daemon config anymore — each component takes its own CLI args and/or YAML file.

## `rhd start` — Process Supervisor Config

`packages/rhd_app/src/commands/start.rs`: `StartConfig { children: Vec<ChildConfig> }`, `ChildConfig { name, cmd, cwd?, args? }` (serde_yaml). Relative `cwd` resolves against the config file's directory. Child stdout/stderr are forwarded with `[name]` prefixes.

A `children` entry for the sub-chat plugin (the binary takes CLI args only — no config file; full example list in [features/configuration.md](features/configuration.md)):

```yaml
- name: sub_chat
  cmd: ./target/release/rhd_plugin_sub_chat
  args: ["--server-url", "ws://127.0.0.1:8080/"]
```

## Chat Server

`packages/rhd_chat_server/src/config.rs`: clap `Config { host, port, db_path, clear_pending_acks }`. Defaults: `127.0.0.1:8080`, `./rhd_db` (creates `chats.db` inside). `--clear-pending-acks` deletes pending custom-event acknowledgments before startup (recovery utility).

## AI Completions Plugin

`plugins/rhd_plugin_ai_completions/src/config.rs`:

- `PluginConfig { credentialsConfig: String, ai_completions: AiCompletionsConfig }`
- `AiCompletionsConfig { models: HashMap<String, ModelConfig> }`
- `ModelConfig { alias?, baseUrl?, apiKey?: ApiKeyConfig { cred }, model?, sendReasoningContent? (default true) }`
- `load_config(path)`: parses YAML, resolves `credentialsConfig` relative to the config file, validates a `default` model exists, and validates alias targets resolve. `ConfigError` variants: MainConfigFileRead, CredentialsFileRead, Parse, Validation.
- `load_credentials(path)` + `resolve_api_key(config, cred_name)`: credentials file is a flat `HashMap<String, String>` (name → key); missing credential is a validation error.

## System Prompt Plugin

`plugins/rhd_plugin_system_prompt/src/config.rs`: `PluginConfig { systemPrompts: map name → file path }`. Relative paths resolve against the config file's directory; prompts are cached at startup (`CachedPrompt`), missing files fail startup.

## Commands Plugin

`plugins/rhd_plugin_commands/src/config.rs`: `PluginConfig { #[serde(default)] commands: map name → CommandDef }`. The root deliberately does NOT use `deny_unknown_fields` — the `commands:` section lives in the shared `rhd.yaml` beside other plugins' sections, so foreign top-level keys are ignored (like system_prompt/ai_completions/mcp roots); strictness is per-command. serde untagged model (variant order is load-bearing): `CommandDef = Multi(Vec<CommandStep>) | Single(CommandStep)`, `CommandStep = PromptPath(String) | Spec(CommandSpec)` (a bare string is prompt shorthand, role `user`). `CommandSpec` is internally tagged by `type` — `chat_tags {add,remove}` | `message_tags {add,remove}` | `prompt {role (default user), prompt}` — with `deny_unknown_fields`. `load_config(path) → Result<CommandRegistry, ConfigError>` validates names `^[A-Za-z0-9_]+$`, resolves prompt paths against the config file's directory (absolute paths kept verbatim), reads+caches each prompt file (fail fast on missing), restricts prompt roles to user/system/assistant (`tool` rejected), and errors on tag steps with empty add+remove or empty tag strings. `ConfigError`: MainConfigFileRead, Parse, InvalidCommandName, PromptFileRead, InvalidPromptRole, EmptyTags, EmptyTag.

## MCP Plugin

`plugins/rhd_plugin_mcp/src/config.rs`: `PluginConfig { servers: Vec<ResolvedServer> }`; entries (`McpServerEntry`) carry `id?`, `name`, `cmd`, `args`, `cwd?`, `env`, `registerOnTag?`. Strict parsing via `deny_unknown_fields`.

## AI Proxy

`packages/rhd_ai_proxy/src/config.rs`: YAML config with `Proxy`, `Target`, `EnvApiKey`, `ModelConfig`, `Retry`, `RateLimit` structs plus `Decisions` / `DecisionProvider` (`src/config/decisions.rs`); strict parsing via `deny_unknown_fields`. Optional `proxy.retry` (`responseTimeoutSecs` ≥ 1, `maxAttempts` default 3, disabled when omitted) aborts and transparently retries completions requests that get no upstream response headers in time — terminal `504` on timeout exhaustion, `502` on transport exhaustion; other paths are never timed out or retried. Optional `proxy.maxConcurrentRequests` (≥ 1) caps requests in flight and optional `proxy.rateLimit` (`requests` ≥ 1 per sliding window of `perSeconds` ≥ 1) caps the send rate; both apply to every upstream send (retries included) and queue the excess FIFO before the send (`src/rate_limit.rs`, `src/proxy/upstream.rs`). With `rateLimit` on, an upstream `429` pauses the limiter for a cooldown (1 s, doubling per consecutive 429, capped at 30 s, `retry-after` as a lower bound) and the request is resent verbatim at most twice before the `429` is passed through.

### Decisions endpoint (`proxy.decisions`)

Optional. The request and answer format is in [jev-models.md](jev-models.md). Code: `src/config/decisions.rs`; `src/proxy/decisions.rs` with `decisions/exchange.rs` (one provider attempt) and `decisions/reply.rs` (the client reply); `src/proxy/decisions_response.rs` (classification and normalization).

- **Routes.** `POST` on each `paths` entry (default `[/decisions]`); other methods there get `405`; everything else still goes through the catch-all. A body that is not a JSON object with a string `model` is `400` before any upstream request.
- **Provider chain.** `providers[]` is `{ name, model, path, apiKey?, unwrap? }` in priority order. `anyModel` (default `any`) tries every provider in order and returns the first valid answer; a listed model goes to its provider only (one attempt, no fallback); anything else is `404` naming the known models. A valid answer is a `2xx` whose unwrapped body is an object with an `answers` object — the contents are not inspected, so a refusal or an empty object counts.
- **Upstream request.** A provider `path` starting with `/` replaces the path of `target.path` (same origin, query dropped), otherwise it must be an absolute http(s) URL; `apiKey` overrides `target.apiKey`; `unwrap` is the body key of a wrapped payload (errors included). Only the top-level `model` is rewritten. The client's `accept-encoding` is dropped because the answer has to be parsed as JSON.
- **Timeout and admission.** `responseTimeoutSecs` (default 10) bounds the wait for the headers and, separately, for the body of each attempt (8 MiB cap), so a request can take `2 × responseTimeoutSecs × providers` plus queueing. Attempts go through `send_upstream` with `max_attempts: 1` — no retry on the same provider — and share the concurrency cap, the rate limiter and the `429` backoff. A failing first provider therefore costs every `anyModel` request its failure latency, up to the full timeout.
- **Errors.** When the chain is exhausted the last upstream `4xx` wins, else the last outcome stands: a `5xx` keeps its status and body, an invalid `2xx` or transport error gives `502`, a timeout `504`. Error bodies are `{"error": {"code", "message"}}`: an upstream body that already has an `error` key passes unchanged, any other is wrapped as `error.upstream`.
- **Response.** One JSON document, re-serialized (key order and float notation may differ from the upstream bytes); the upstream's `content-length`, `content-type` and `content-encoding` are not passed on because they described the original bytes. A success gets a generated `id` (`dec-…`) and the provider `name` where they are missing; `model`, `answers` and `usage` are never touched. Every response carries `x-ai-proxy-attempts` (providers tried, `0` when rejected), a success also `x-ai-proxy-provider`.
- **Validation.** `ConfigError::InvalidDecisions` with a message that names the rule, e.g. `duplicate paths entry "/decisions"` or `provider "alpha": …` for a `path` or `apiKey` that does not resolve. Rejected: empty `providers` or `paths`; a path without a leading `/`; a completions-like path (`would shadow the completions proxy`); a duplicate path (it would make the router panic at startup); `responseTimeoutSecs` below 1; an empty `anyModel`; duplicate provider names or models; `anyModel` listed as a provider model.
- **Logging.** `decisions endpoint enabled` at startup (paths, provider count). Per request: `decisions request` (model, mode, chain), `decisions request served`, `decisions request failed` (warn), `decisions request rejected` (warn — a `400`/`404` before any attempt) and `decisions attempt failed` (warn — provider and outcome). Bodies are never logged.
- **Chat logging.** No extra configuration: with `proxy.logging` on, every request whose body could be read is written to `decision_requests` in `chats.sqlite3` — one row per request, not per attempt. Inserted on arrival in `handle_decisions`, before validation, so a `400`/`404` rejection gets a row with `attempts 0` (an unreadable body leaves none); completed in `respond()` (`src/proxy/decisions/reply.rs`, the single exit of every decisions response) with status, the answering provider, attempts, the reply's `answers` / `error.message`, its `model` and `usage` (`response_model`, `usage`), and the raw reply. `status IS NULL` means in flight. Code: `src/logging/decisions.rs`. Both writes are awaited before the response and are best-effort (`tracing::warn`). The logging schema is version 4: a stamped v2/v3 database is upgraded in place when the proxy opens it (re-apply the `IF NOT EXISTS` DDL, then `ALTER TABLE … ADD COLUMN` for the v4 columns `response_model` and `usage` on `requests` and `decision_requests` — `add_v4_columns` in `src/logging/schema.rs`, skipped where the column exists — then stamp 4; upgrades are additive), an unversioned v1 file and newer versions fail with `LoggingError::IncompatibleSchema`. Columns: "Chat logging" in `packages/rhd_ai_proxy/README.md`.

## CLI (`rhd_app`)

`packages/rhd_app/src/cli.rs`: clap subcommands for chat ops, `messages`, `queue`, `create-chat`, plugins, tag management, and `start <config>`. Connects to `ws://127.0.0.1:8080/` via `rhd_chat_client`. Outputs JSON.
