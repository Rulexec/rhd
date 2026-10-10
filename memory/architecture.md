# Architecture

## Core Components

**rhd_ai_client**:
- AI client wrapper for OpenAI-compatible APIs
- Replaces the old `rhd_ai` package
- Provides streaming chat completions with tool support

**rhd_db**:
- `ChatDb`: SQLite database wrapper for chat persistence (chats and messages)
- Uses WAL mode for better concurrency and crash recovery
- Thread-safe via `Mutex<Connection>`
- (Legacy: `ScenarioDb` next-ID counter remains in `lib.rs` but has no consumers)
- Chat operations: `create_chat()`, `list_chats()`, `get_chat()`, `delete_chat()`, `update_chat_title()`, `touch_chat()`
- Message operations: `add_message()`, `get_messages()`, `get_message()`, `truncate_messages()`, `update_message()`
- Plugin state operations (`chat_db/plugin_states.rs`): `upsert_plugin_state()` (fresh insert → version 1, update bumps version and clears tombstone), `remove_plugin_state()` (tombstone + version bump, `None` if nothing live), `get_plugin_states()` (live rows, optional plugin/schema filters), `get_plugin_state()` (single row including tombstones, for subscribe catch-up)
- `plugin_states` table: PK `(plugin_id, key)`, columns `content`, `format` (CHECK `markdown`|`json`), `schema`, `version` (server-managed, monotonic across update/remove/re-create), `is_removed` tombstone, `updated_at`; FK `plugin_id → plugins(plugin_id) ON DELETE CASCADE`; index on `schema`
- Database file: `<dbDir>/chats.db` (chats)

**rhd_mcp_client**:
- `McpConfig`: MCP server configuration (cmd, args, cwd, env)
- `McpClient`: MCP client implementation with stdio transport
- `ToolDefinition`, `ToolResult`: Tool types for MCP protocol
- `McpClientTrait`: Trait for MCP client implementations
- (Legacy: `BuiltinTools`/`rhd_set_flag` and `pid()` remain in the crate but have no consumers)

**rhd_chat_api**:
- API types for chat WebSocket protocol
- Defines request/response types for chat operations
- Event types for real-time updates
- Plugin state types: `PluginState` (identified by `(plugin_id, key)`), `StateFormat` (`Markdown`/`Json`, serialized lowercase), `StateVersionRef` (`pluginId`/`key`/`version` held by the consumer; `version: 0` = "send latest")
- Plugin state methods: `updatePluginState`, `removePluginState`, `getPluginStates`, `subscribePluginStates`, `unsubscribePluginStates`
- Plugin state events: `pluginStateChanged`, `pluginStateRemoved`

**rhd_chat_server**:
- WebSocket server for chat storage and management
- Handles chat persistence, message streaming, and plugin management
- Uses `rhd_db` for data persistence
- **StreamManager**: In-memory manager for active streams. Keyed by chat ID (1:1 relationship). Supports:
  - `push(chat_id, reasoning_delta, content_delta, tool_calls_delta)` — Accumulate deltas, bump the per-stream `seq`, and notify subscribers (`StreamMessage { seq, chunk }`).
  - `subscribe_and_get(chat_id, connection_id)` — Atomically return current state (incl. `seq`) and subscribe to future chunks. Subscribers are tracked per connection: a repeat subscribe from the same connection replaces its old subscription (the dropped sender closes the old forwarding channel) — this is the server-side duplicate-delivery guard.
  - `unsubscribe(chat_id, connection_id)` — Remove the connection's subscription (`streamUnsubscribe` method; also used by the frontend when leaving a chat mid-stream).
  - `remove_connection(connection_id)` — Drop the connection's subscriptions from all streams; called from `handle_connection` on disconnect.
  - `finish(chat_id)` — Finalize stream, notify subscribers with the final `seq`, and clean up.
  - The forwarding task spawned per `streamSubscribe` exits on `Finished`, on `streamUnsubscribe`, or when `send_to_connection` reports the connection gone (it returns `bool`).
- **Plugin state handlers** (`handlers/plugin_state.rs`): implement the five state methods; broadcast `pluginStateChanged`/`pluginStateRemoved` to all plugin-state subscribers. Write operations require the connection's registered plugin id.
- `SubscriptionManager.plugin_states_subscribers`: connection set subscribed to plugin state events. `subscribe_plugin_states` registers the connection under the write lock BEFORE reading the catch-up snapshot (register-before-snapshot atomicity): a change landing in between is either already in the snapshot or delivered as a live event; duplicates are made harmless by client-side version gating.
- States survive plugin disconnect (rows persist; consumers treat them as "last known" for inactive plugins); FK cascade deletes them with the plugin on `removePlugin`.
- Chat tags are free-form server-visible strings; one carries cross-plugin meaning: `paused` is honored by `rhd_plugin_ai_completions`, which skips triggering on paused chats (`trigger_detection` gate; see features/plugins.md "Sub Chat Plugin" for the product view).

**rhd_chat_client**:
- WebSocket client for connecting to `rhd_chat_server`
- Provides methods for chat operations: list chats, get chat, create chat, add messages, etc.
- Handles real-time event subscriptions and streaming
- Typed plugin state methods: `update_plugin_state`, `remove_plugin_state`, `get_plugin_states`, `subscribe_plugin_states`, `unsubscribe_plugin_states`
- `on_plugin_state_event(callback)`: single callback for both `pluginStateChanged`/`pluginStateRemoved`; returns a `CancellationToken` — dropping or cancelling it unsubscribes
- `ChatMonitor.subscribe_to_all_chats` tolerates-and-skips per-chat subscribe failures (a chat deleted between snapshot and subscribe is dropped from tracked state instead of aborting the monitor)

**rhd_app** (CLI tool):
- Command-line interface for interacting with `rhd_chat_server`
- Uses `rhd_chat_client` for WebSocket communication
- Commands: `chats list`, `messages <chat_id>`, `queue <chat_id>`, `create-chat <title>`, `plugins list`, `plugins remove <plugin_id>`, `queue add <chat_id> <content>`
- Outputs JSON for easy parsing and scripting

**rhd_plugin_ai_completions**:
- AI completions plugin for the chat server
- Processes queued messages and generates AI responses
- Integrates with `rhd_chat_client` and `rhd_chat_server`

**rhd_mock_ai_provider**:
- Mock AI provider for testing
- Simulates AI API responses for integration testing

## Frontend State Management

### MobX Integration

The frontend uses MobX for state management with the following patterns:

#### Store Structure
- Root `AppStore` provides access to substores via lazy getters
- Substores: `ConnectionStore`, `ChatsListStore`, `ChatStore`, `PluginsStore`
- Stores receive API via constructor for dependency injection

#### MobX-to-Svelte Bridge
```typescript
// In component
const appStore = getAppStore();
const messagesGetter = mobxObservable(() => appStore.chat.messages); // top level (registers onDestroy)
let messages = $derived(messagesGetter());
// Use messages in template
```

#### Async Operations
```typescript
*loadData() {
  const result = yield* yieldPromise(this.#api.getData());
  this.data = result;
}
```

#### Testing
- Mock `ChatApi` interface for store tests
- Mock AppStore for component tests
