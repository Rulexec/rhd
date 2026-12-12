# File Structure Reference

> **Note**: This file list may not be fully accurate. If you find issues like references to non-existing files or inaccurate descriptions, fix them immediately.

```
packages/rhd_app/src/
├── main.rs           # CLI entry point, command dispatch
├── cli.rs            # clap argument definitions
└── commands/
    ├── mod.rs         # Command module exports
    ├── chats.rs       # List chats / add-tag / remove-tag commands
    ├── messages.rs    # View chat messages command
    ├── queue.rs       # View + add queued message commands
    ├── create_chat.rs # Create chat command
    ├── plugins.rs     # List + remove plugin commands
    └── start.rs       # Process supervisor (spawn children from YAML config)

packages/rhd_db/src/
├── lib.rs            # Module exports, DbError, (legacy ScenarioDb — unused)
├── tests.rs          # DB tests
└── chat_db/
    ├── mod.rs        # ChatDb, ChatInfo, Message, chat/message persistence
    ├── chats.rs      # Chat CRUD operations
    ├── messages.rs   # Message CRUD operations
    ├── plugin_states.rs # plugin_states table ops (upsert, tombstone remove, get)
    ├── schema.rs     # Database schema definitions
    └── tests/
        ├── mod.rs
        ├── helpers.rs
        ├── chat_tests.rs
        ├── message_tests.rs
        ├── migration_tests.rs
        └── plugin_state_tests.rs

packages/rhd_mcp_client/src/
├── lib.rs            # McpConfig, ToolDefinition, ToolResult, McpClientTrait
├── client.rs         # MCP client implementation
├── protocol.rs       # MCP JSON-RPC protocol types
├── transport.rs      # stdio transport for MCP servers
└── builtin.rs        # BuiltinTools (scenario-era vestige — unused)

packages/rhd_chat_api/src/
├── common.rs           # Chat, Message, PluginState, StateFormat, StateVersionRef types
├── methods/
│   ├── update_plugin_state.rs        # updatePluginState request/response
│   ├── remove_plugin_state.rs        # removePluginState request/response
│   ├── get_plugin_states.rs          # getPluginStates (filters: pluginId, schema)
│   ├── subscribe_plugin_states.rs    # subscribePluginStates (catch-up by held versions)
│   └── unsubscribe_plugin_states.rs  # unsubscribePluginStates
└── events/
    ├── plugin_state_changed.rs       # pluginStateChanged event payload
    └── plugin_state_removed.rs       # pluginStateRemoved event payload

packages/rhd_chat_server/src/
├── subscriptions.rs    # SubscriptionManager (incl. plugin_states_subscribers)
└── handlers/
    └── plugin_state.rs # Plugin state handlers (register-before-snapshot subscribe)

packages/rhd_chat_client/src/
└── client.rs           # ChatClient incl. typed plugin state methods + on_plugin_state_event

packages/rhd_commands_parser/src/
├── parser.rs           # Pure leading slash-command parser (shared with frontend via wasm)
├── partial.rs          # active_token: caret-aware autocomplete analysis on top of parse
└── wasm.rs             # wasm-bindgen exports (feature-gated `wasm`; built by mise run build-commands-wasm)

packages/rhd_ai_proxy/
├── src/
│   ├── main.rs         # Binary entry: --config, the "… enabled" startup lines, listener on 127.0.0.1:<port>, ctrl-C shutdown
│   ├── lib.rs          # Module list only (config, logging, proxy, rate_limit, timing, transform)
│   ├── config.rs       # Config::load; Proxy, Target, EnvApiKey, ModelConfig, Retry, RateLimit structs
│   ├── config/
│   │   ├── decisions.rs          # Decisions / DecisionProvider: provider URL + key resolution, startup validation
│   │   ├── decisions_tests.rs    # Unit tests for the decisions section
│   │   ├── rate_limit_tests.rs   # Unit tests for the retry / rateLimit / maxConcurrentRequests sections
│   │   └── config_tests.rs       # Unit tests for the rest of the config
│   ├── transform.rs    # Per-model `extraBody` injection; the timeout-retry "Continue" nudge
│   ├── rate_limit.rs   # Sliding-window limit (`requests` per `perSeconds`) with FIFO queue; cooldown after an upstream 429
│   ├── timing.rs       # ExchangeTimings: phase boundaries, DEBUG milestones, one INFO summary per request
│   ├── timing/
│   │   └── timing_tests.rs       # Unit tests for timing.rs
│   ├── proxy/
│   │   ├── mod.rs                # build_router, request handler, URL building, header filtering, streaming pass-through
│   │   ├── upstream.rs           # send_upstream: admission (concurrency cap, rate limit), timeout, retry, 429 backoff
│   │   ├── tests.rs              # Unit tests for the proxy module
│   │   ├── decisions.rs          # Decisions endpoint: state, provider chain per `model`, the handler; inserts the request's logging row
│   │   ├── decisions_response.rs # Classification of one upstream answer; normalized success / error bodies
│   │   └── decisions/
│   │       ├── exchange.rs       # One provider attempt: body rewrite, send, timed body read, header pass-through
│   │       └── reply.rs          # Client reply: proxy headers, JSON error shape, timing summary; completes the logging row
│   └── logging/                  # Optional logging into its own SQLite DB (proxy.logging, schema v5): completions chats + decisions requests; see memory/proxy-logging-storage.md
│       ├── mod.rs                # Module list; re-exports LoggingDb and friends (decisions logging pair, migrate, prune)
│       ├── schema.rs             # v5 DDL, version stamping, open-time version guard (pre-v5 → `migrate` hint; newer → reject)
│       ├── schema_tests.rs       # Unit tests for schema.rs (in a sibling file to stay under 400 lines)
│       ├── blobs.rs              # Shared content-addressed store: blake3 hash, zstd-or-raw codec, put/get with dedup
│       ├── spans.rs              # Byte-exact JSON span extraction (`messages[]`, `tools`, `state`, `questions`); re-exports template framing
│       ├── spans_tests.rs        # Unit tests for spans.rs (in a sibling file to stay under 400 lines)
│       ├── template.rs           # Binary template framing (`0x00` raw fallback, `0x01` span template): encode + byte-exact decode
│       ├── db.rs                 # LoggingDb: connections, record_request/complete_request, v5 read helpers (read_raw_*, read_response_assembled)
│       ├── db_tests.rs           # Unit tests for db.rs (in a sibling file to stay under 400 lines)
│       ├── capture.rs            # Request lifecycle: record on arrival, tee the stream, persist at the end
│       ├── chat_match.rs         # Chat identity: canonical message forms, rolling prefix hashes
│       ├── classify.rs           # Frontier-based classification: retry, continuation, branch, new chat
│       ├── messages.rs           # Normalized `messages` rows for a chat's conversation (payload in `blobs`, compared by `canonical_hash`)
│       ├── sse.rs                # Assembling assistant messages (content, tool calls, reasoning deltas) from SSE responses
│       ├── response_meta.rs      # What a reply says about itself: `model`, `usage`, and the `response_meta` envelope, from JSON or SSE
│       ├── decisions.rs          # Decisions logging: `decision_requests` + `decision_raw` rows, completed with the reply
│       ├── decisions_tests.rs    # Unit tests for decisions.rs (in a sibling file to stay under 400 lines)
│       ├── prune.rs              # 24-hour SSE retention sweep (`response_body` → NULL, `response_pruned = 1`) + 5-hour background task
│       ├── migrate.rs            # Offline `rhd_ai_proxy migrate`: locking, table-by-table copy, verification, atomic in-place replace
│       ├── migrate_copy.rs       # Migration copy of chats, prefix hashes, requests + raw, and messages (metadata backfill, SSE pruning)
│       ├── migrate_decisions.rs  # Migration copy of `decision_requests` → v5 shape
│       └── migrate_tests.rs      # Unit tests for the migration (in a sibling file to stay under 400 lines)
├── tests/
│   ├── proxy_tests.rs            # E2E: proxy in front of local upstreams
│   ├── retry_tests.rs            # E2E: proxy.retry (timeout + transparent retry)
│   ├── queue_tests.rs            # E2E: rate limit and concurrency cap queues
│   ├── backoff_tests.rs          # E2E: reactive 429 backoff
│   ├── logging_tests.rs            # E2E: what a logged completions exchange stores (raw bodies, assembled reply) and skips
│   ├── logging_failure_tests.rs    # E2E: logging of failed/timed-out/retried exchanges; the unversioned-database guard
│   ├── logging_classification_tests.rs # E2E: chat grouping (continuation, retry, subset branch, edited fork)
│   ├── logging_tools_tests.rs      # E2E: tool calls and tool results in `messages`
│   ├── logging_support/
│   │   └── mod.rs                # Shared harness for the `logging_*_tests` binaries: local upstreams, a logging proxy, DB polling
│   ├── decisions_tests.rs        # E2E: provider chain and failover of the Decisions endpoint
│   ├── decisions_contract_tests.rs # E2E: Decisions client contract (validation, normalization, keys, paths)
│   ├── decisions_logging_tests.rs  # E2E: the `decision_requests` row a request leaves; v2 rejection + offline `migrate` upgrade
│   ├── usage_logging_tests.rs      # E2E: a reply's `model` and `usage` in the `requests` row; nothing asked of the upstream
│   └── decisions_support/
│       └── mod.rs                # Shared harness: a scripted upstream and a proxy in front of it (optionally with logging); the v2 schema fixture
├── README.md                     # User docs: config, retry, rate limit, Decisions endpoint, chat + decisions logging
└── proxy.example.yaml            # Annotated example config

plugins/rhd_plugin_mcp/src/
└── status.rs           # McpStatusTracker: per-server run status, mcpStatus:1 state pushes

plugins/rhd_plugin_commands/src/
└── state.rs            # commands:1 state payload + one-time push after registration

plugins/rhd_plugin_choice/src/
└── plugin.rs           # Registers rhd_choice tool per chat (no tool-call handling)

templates/mcp_internal/rhd_choice/
└── tool_definition.json # rhd_choice tool schema (question + options)

frontend/src/lib/components/
├── ChoicePrompt.svelte  # Choice question card: option buttons + manual answer input
├── McpStatusList.svelte # MCPs tab rendering mcpStatus:1 states per server
├── PluginList.svelte    # Plugins tab with collapsed "State (n)" sections
├── CommandAutocomplete.svelte # Slash-command suggest popup above message input
└── MessageInput.svelte  # Chat input; owns autocomplete trigger/keyboard/insertion

frontend/src/lib/commands/
├── states.ts            # Parse + merge commands:1 states into deduped CommandEntry[]
├── filter.ts            # Case-insensitive fuzzy filter (exact > prefix > subsequence)
└── token.ts             # Adapter over wasm commands parser (findActiveCommandToken)

frontend/src/lib/wasm/commands-parser/
└── rhd_commands_parser_bg.wasm (+ JS glue) # Committed artifact; regenerate via mise run build-commands-wasm

frontend-proxy/src/              # Dev-only viewer of the proxy's logging DB (memory/frontend/proxy-logs-viewer.md)
├── App.svelte                   # Shell: header (title, tabs, Refresh), the chats layout or the Decisions view
├── main.ts                      # Mounts App
├── context.ts                   # Svelte context key for the ProxyLogsStore (get / set)
├── global.css                   # Design tokens (colors, spacing, type scale)
├── util/
│   ├── async.ts                 # yieldPromise: typed `yield*` helper for generator flows
│   └── mobxObservable.svelte.ts # Bridges a MobX read into Svelte reactivity (call at component init)
├── server/                      # Vite plugin: read-only JSON API over the logging SQLite DB
│   ├── index.ts                 # Plugin export
│   ├── plugin.ts                # Logging-dir resolution (fail-fast) + the middleware plugin
│   ├── db.ts                    # openLogsDb: read-only connection, schema version guard
│   ├── fixture.ts               # Test fixture: the proxy's DDL (duplicated) + seed helpers
│   ├── queries.ts               # SQL for chats / requests / decisions
│   ├── routes.ts                # URL → route matching + handlers
│   └── *.test.ts                # server.test.ts, queries.test.ts, decisions.test.ts
├── lib/
│   ├── api/
│   │   ├── schemas.ts           # Zod schemas: the single server ↔ client contract
│   │   ├── ProxyLogsApi.ts      # ProxyLogsApi interface, ApiError, defaultProxyLogsApi
│   │   └── proxyLogsApiImpl.ts  # Fetch implementation
│   ├── styles/common.module.css # Shared CSS-module classes (buttons, muted / error text, banners)
│   └── components/              # One component + *Harness.svelte + *.test.ts each
│       ├── ChatsList.svelte     # Sidebar: chat summaries
│       ├── ChatDetailView.svelte# Conversation + index panel + scroll orchestration
│       ├── ConversationView.svelte # Timeline of conversation turns
│       ├── ConversationIndex.svelte # Index panel: the navigable skeleton of the turns
│       ├── RequestTimeline.svelte  # Raw-request rows of a chat (collapsible)
│       ├── RequestDetailView.svelte # Raw bodies of one request (drill-down)
│       ├── RefreshButton.svelte # Header refresh
│       ├── StatusMessage.svelte # Shared loading / error / empty display
│       ├── RawBodyView.svelte   # Pretty-printed raw body
│       ├── ViewerTabs.svelte    # Header tabs Chats | Decisions (controlled)
│       ├── DecisionsView.svelte # Decisions tab: requests table + expandable detail rows
│       └── DecisionDetailView.svelte # Raw request / response bodies of one decisions request
└── stores/
    ├── ProxyLogsStore.ts             # MobX root store (generator flows)
    ├── ProxyLogsStore.test.ts        # Chats tab tests
    └── ProxyLogsStoreDecisions.test.ts # Decisions tab tests

```
