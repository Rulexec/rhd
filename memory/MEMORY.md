# RHD Project Knowledge Base

## Project Overview

RHD is a Rust-based AI chat platform. A WebSocket chat server (`rhd_chat_server`) stores persistent chats in SQLite and coordinates plugins that provide behavior: AI completions with streaming responses, MCP servers exposed as chat tools, system prompt injection, todo-list tracking, and choice prompts. Clients (web frontend, CLI) connect over WebSocket. (Historical note: the earlier daemon/scenario-execution architecture, including Unix socket IPC, was removed; only vestigial dead code remains in `rhd_db`/`rhd_mcp_client`.)

## Multi-Crate Workspace Structure

```
rhd/
├── Cargo.toml (workspace root)
├── plans/            # Implementation plans
│   ├── archive/      # Completed/historical plans
│   └── milestones/   # Feature milestone plans
├── memory/           # This knowledge base (split by topic)
│   ├── features/     # Product-scoped feature documentation
│   ├── frontend/     # Frontend-specific documentation
├── packages/
│   ├── rhd_ai_client/      # AI client wrapper
│   ├── rhd_ai_proxy/       # OpenAI-compatible request proxy + optional Decisions endpoint
│   ├── rhd_mock_ai_provider/ # Mock AI provider for testing
│   ├── rhd_db/             # SQLite database layer
│   ├── rhd_mcp_client/     # MCP protocol client for tool usage
│   ├── rhd_chat_api/       # Chat API types and protocol definitions
│   ├── rhd_chat_server/    # WebSocket server for chat management
│   ├── rhd_chat_client/    # WebSocket client for chat server
│   └── rhd_app/            # CLI tool + `rhd start` process supervisor
├── plugins/
│   ├── rhd_plugin_ai_completions/  # AI completions plugin
│   ├── rhd_plugin_commands/        # Queued-message slash-commands plugin
│   ├── rhd_plugin_mcp/             # MCP servers-as-chat-tools plugin
│   ├── rhd_plugin_system_prompt/   # System prompt injection plugin
│   ├── rhd_plugin_sub_chat/        # Delegated subchat spawning plugin
│   ├── rhd_plugin_todo_list/       # Todo list tool-tracking plugin
│   └── rhd_plugin_choice/          # Choice-question tool plugin
├── frontend/               # Svelte + MobX web UI
├── frontend-proxy/         # Dev-only Svelte viewer for rhd_ai_proxy chat-logging SQLite DB
└── templates/              # Shared templates embedded via include_dir!
```

## Documentation Structure

### Product-View vs Implementation

The knowledge base is organized into two layers:

**Top-level files** (`architecture.md`, `configuration.md`, `protocols.md`, etc.):
- **Implementation details**: crate APIs, database schemas, protocols, internal architecture
- **When to read**: When implementing or modifying code in specific areas
- **Contains**: Function signatures, struct definitions, database schemas, protocol messages, key file paths

**Features files** (`features/chat.md`, `features/configuration.md`, etc.):
- **Product-view only**: what the feature does, user interactions, behavior, configuration
- **When to read**: When understanding what a feature does from a user perspective
- **Contains**: User workflows, UI behavior, configuration options, error handling from user perspective
- **Does NOT contain**: Database schemas, internal crate APIs, protocol details, key file paths

**Pattern**: Features files describe "what it does" (product behavior), top-level files describe "how it's built" (implementation).

## Planning Conventions

**Plan File Naming**: Always use descriptive file names for plans in the `plans/` directory. Never use generic names like `plan.md`, `plan-1.md`, or `draft.md`. Instead, use short, meaningful names that describe the plan's purpose:

- ✓ `path-alias-setup.md` — describes setting up `@` path aliases
- ✓ `websocket-refactor.md` — describes WebSocket refactoring work
- ✓ `chat-persistence.md` — describes chat persistence implementation
- ✗ `plan.md` — too generic, doesn't indicate what the plan covers
- ✗ `draft.md` — unclear purpose
- ✗ `todo.md` — doesn't describe the actual work

When creating a new plan, choose a name that captures the main feature or change being implemented. This makes it easy to identify plans at a glance and keeps the `plans/` directory organized.

## Knowledge Base Index

**IMPORTANT**: Always read [development.md](development.md) before starting any work. It contains project conventions, testing practices, and commit guidelines.

Detailed documentation is split into topic-specific files. Read the relevant file when you need deep knowledge about a specific area:

| File | When to read |
|------|-------------|
| [architecture.md](architecture.md) | When working on crate structure, core component APIs, or understanding how crates relate to each other |
| [configuration.md](configuration.md) | When working on component configs (server args, plugin YAML, credentials, `rhd start` children) or on the AI proxy: retry, rate limit, the Decisions endpoint |
| [jev-models.md](jev-models.md) | When sending requests to Jev-like (System One decision) models or reading their answers: Decisions and System One request formats, the four question types and their answer shapes, refusals, usage, and what the proxy changes |
| [protocols.md](protocols.md) | When working on the chat WebSocket protocol: request/response envelopes, methods, events, subscriptions |
| [development.md](development.md) | When planning features, running tests, committing code, or needing to understand project conventions and error handling |
| [file-structure.md](file-structure.md) | When you need to find which file contains specific functionality or understand the project layout |
| [backend-e2e.md](backend-e2e.md) | When working on backend tests, plugin E2E tests, or the mock AI provider |
| [debugging.md](debugging.md) | When any test fails |
| [frontend/MEMORY.md](frontend/MEMORY.md) | When working on frontend code, MobX stores, component patterns, or frontend architecture |
| [frontend/proxy-logs-viewer.md](frontend/proxy-logs-viewer.md) | When working on frontend-proxy, the proxy-logs viewer, its vite middleware SQLite API, or VITE_PROXY_LOGS_PATH |
| [proxy-logging-storage.md](proxy-logging-storage.md) | When reading, querying, migrating, or modifying `rhd_ai_proxy`'s logging SQLite database (`chats.sqlite3`, schema v5: `blobs`, zstd codecs, byte-exact span templates, 24h SSE pruning) |

## Token Saving Guidelines

When exploring the RHD codebase, **ALWAYS prioritize tokensave tools** over brute-force file reads or wide directory scans. The tokensave MCP server provides indexed access to code structure, call graphs, and dependencies, making it significantly more efficient than manual file exploration.

### Preferred Approach

Use these tokensave tools to understand code architecture:

- **`tokensave_context`** — Get relevant symbols, relationships, and code snippets for a task. Use this first to understand what code is relevant to your work.
- **`tokensave_search`** — Find symbols by name or keyword. Use this to locate specific functions, structs, traits, or modules.
- **`tokensave_related`** — Discover related symbols and dependencies. Use this to understand call chains, trait implementations, and code relationships.
- **`tokensave_body`** — Retrieve the full source of a symbol by name. Use this when you need to see the implementation details of a specific function or type.

### What to Avoid

**Do NOT** use these approaches for code exploration:

- ❌ Brute-force file reads (`read_file` on multiple files to "find" code)
- ❌ Wide directory scans (`list_files` with `recursive: true` to explore structure)
- ❌ Manual grep/search across files to locate functionality
- ❌ Reading entire files to understand their purpose

### Example: Finding Tool Loop Code

Instead of scanning directories or reading files to find where the tool loop is implemented, use tokensave:

```
tokensave_search(query="tool loop")
```

This immediately returns relevant symbols and their relationships without manual file scanning.

### When to Use File Reads

File reads are appropriate **only after** you've identified the specific file and line range you need to examine via tokensave. Use `read_file` to:

- View the full implementation of a symbol you've already located
- Read configuration files, documentation, or test data
- Examine specific line ranges when you know exactly what you need

## Product Features

Product-scoped feature documentation (what the feature does, not how it's implemented):

| File | When to read |
|------|-------------|
| [features/chat.md](features/chat.md) | Understanding chat feature, streaming, model selection, message editing, delete all chats, auto-scroll, queue messages, tools management, chat tag UI, messages/tools tabs |
| [features/mcp-plugin.md](features/mcp-plugin.md) | Understanding the MCP plugin: spawning MCP servers, `<name>:` tool prefixes, worktree/`registerOnTag` chat gating, tool-call execution and result push, per-server status reporting |
| [features/configuration.md](features/configuration.md) | Understanding config files, credentials, model aliases, CLI arguments |
| [features/testing.md](features/testing.md) | Understanding E2E test infrastructure, mock server, test utilities |
| [features/cli.md](features/cli.md) | Understanding CLI usage details, commands, and arguments |
| [features/templates.md](features/templates.md) | Understanding template registry, template loading, and rendering |
| [features/plugins.md](features/plugins.md) | Understanding plugin system, plugin lifecycle, custom event coordination (rejection, context fields), plugin states (exposure, versioning, state schemas like `mcpStatus:1`), plugin monitoring, event-driven plugin design, AI completions plugin (tags, request fidelity, preDrainQueue), system prompt plugin, commands plugin (queued slash-commands), todo list plugin, tool call tags, mcp plugin (MCP servers as chat tools), sub chat plugin (subchat spawning, paused tag) |
