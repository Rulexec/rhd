# Commands Autocomplete Plan

Slash-command autocomplete in the chat message input, backed by a `commands:1`
plugin state published by `rhd_plugin_commands`.

## Goal

When the user types a `/` command token in the message input at a position
where the commands plugin would actually execute it, show a filtered list of
available commands above the input. Support fuzzy case-insensitive filtering,
keyboard navigation (Up/Down/Tab/Escape/Space), and click-to-insert. Commands
and their descriptions come from a new `commands:1` plugin state merged from
all publishing plugins.

Companion plan: [commands-parser-wasm-plan.md](commands-parser-wasm-plan.md) —
after this feature ships, the TS token-detection logic implemented here is
replaced by the commands plugin's real Rust parser compiled to WASM, so the
frontend grammar can never drift from the plugin's.

## Decisions (confirmed with user)

| Question | Decision |
|----------|----------|
| Where `description` lives in YAML | Inside each tagged step spec (`chat_tags` / `message_tags` / `prompt`). Bare-path shorthand and un-described specs simply have no description. |
| Autocomplete trigger positions | Faithful to the plugin parser grammar (leading run only) — never suggest in dead positions like `hello /ex` or `/unk /ex`. Enforced by re-implementing parser semantics in TS here, then by the shared WASM parser later. |
| State payload contents | Include step definitions (type, tags, role, per-step description) — never prompt file contents. |
| Trailing space after insert | No. `/ex` + Tab → `/example`, caret after the name. |

Additional behavioral decisions (defaults, veto in review if needed):

- **Enter while the list is open sends the message** (not intercepted) — Tab and
  click are the accept actions.
- **Selection wraps around** on Up/Down (Slack-style).
- **Empty query (`/` alone) shows the full command list**; selection resets to
  the first item whenever the filtered list changes.
- **Insertion uses the canonical command name** — the registry is
  case-sensitive (`/Example` would NOT execute), so completion is the fix.
- **Merge across plugin instances**: all `commands:1` states are parsed and
  merged; duplicate command names dedupe first-wins in `(pluginId, key)` order;
  final list sorted by name. States from inactive plugins ("last known") are
  included — command config is static and will work again on reconnect.
- **State push mirrors `rhd_plugin_mcp`**: pushed once right after
  `registerPlugin`; failure is fatal for the plugin (same as MCP's
  `StatusReport` error). No runtime changes → no tracker/loop needed. States
  persist server-side while the plugin is down (existing platform behavior).

## Architecture

### State contract

`rhd_plugin_commands` publishes after registration:

- key: `commands`, format: `json`, schema: `commands:1`

Payload (entries sorted by name — the YAML `commands:` map is a `HashMap`, so
config order is already lost; sorted output keeps the payload stable and dedup
friendly):

```json
{
  "commands": [
    {
      "name": "example",
      "description": "Insert the example prompt",
      "steps": [
        { "type": "chat_tags", "add": ["mcp_on"], "remove": [], "description": "Enable MCP" },
        { "type": "message_tags", "add": [], "remove": [] },
        { "type": "prompt", "role": "user", "description": "Insert the example prompt" }
      ]
    }
  ]
}
```

- Command-level `description` = first non-empty step description (absent when
  no step carries one). `steps` preserve config order; `prompt` steps never
  include file content. All `description` fields are optional.
- A bare-path shorthand command contributes a single
  `{ "type": "prompt", "role": "user" }` step.

### Frontend data flow

`PluginsStore` already fetches/subscribes to ALL plugin states with version
gating — no store changes needed. New pure logic in
`frontend/src/lib/commands/` consumes `pluginsStore.statesWithSchema('commands:1')`
exactly like `McpStatusList.svelte` consumes `mcpStatus:1`.

```mermaid
flowchart TD
  A[User types in textarea] --> B{Active slash token at caret in valid position?}
  B -- no --> C[List hidden]
  B -- yes --> D[Fuzzy filter merged commands by query, case-insensitive]
  D --> E[List shown above input, first item selected]
  E --> F{Key or pointer}
  F -- Up or Down --> G[Move selection, wrap around]
  F -- Tab --> H[Replace whole token with canonical /name, no space, close]
  F -- Space --> I[Close, space typed normally]
  F -- Escape --> J[Close]
  F -- Click outside input or popup --> J
  F -- Click on item --> H
  F -- Enter --> K[Send message as usual]
```

### Trigger rule (faithful grammar)

The plugin parser (`plugins/rhd_plugin_commands/src/parser.rs`) executes only
the **leading run** of commands: leading whitespace is skipped; commands chain
adjacent (`/a/b`) or whitespace-separated; parsing stops at the first unknown
`/token`; a `/` after plain text is just text.

Active-token detection (`findActiveCommandToken(text, caret, names)`):

1. Take the text up to the caret.
2. Find the last `/` such that every char after it (up to the caret) is
   `[A-Za-z0-9_]`. The typed query is that span.
3. The text before that `/` is a valid command position iff it is empty /
   whitespace-only, or `parse(prefix, knownNames)` succeeds with an empty
   remainder (the prefix is entirely a consumed command chain).
4. Replacement range = the `/` through the end of the `[A-Za-z0-9_]` run in the
   FULL text (extends past the caret if the caret sits mid-token).

Consequences: `/` at start → full list; `/a /ex`, `/a/ex` → list after known
`/a`; `hello /ex`, `/unk /ex` → never shown; `/exa` (partial first command) →
shown, because only the *prefix before* the token must parse.

Dismissal mechanics: Escape / Space / click-outside / accept close the list for
the current token; any *different* token (query or position changed) re-arms
it. After Tab/click accept, the resulting token (e.g. query `example`) is also
dismissed so the list does not immediately reopen on the completed name.

## Implementation Steps

### 1. Backend — config: optional `description` on step specs

`plugins/rhd_plugin_commands/src/config.rs`

- Add `#[serde(default)] description: Option<String>` to all three
  `CommandSpec` variants (`ChatTags`, `MessageTags`, `Prompt`).
  `deny_unknown_fields` keeps rejecting typos.
- Add `description: Option<String>` to the matching `ResolvedStep` variants;
  `resolve_step` copies it through.
- `CommandRegistry`: internal map becomes `HashMap<String, Vec<ResolvedStep>>`
  → keep, but add a payload-oriented accessor (see step 2). Existing API
  (`has`, `steps`, `names`, `len`, `is_empty`) is untouched — `executor.rs`
  and parser tests keep working.
- Update `config/tests.rs` fixtures: described and undescribed specs, derived
  description rules, `deny_unknown_fields` still rejects unknown keys.

YAML result:

```yaml
commands:
  tags_example:
    type: chat_tags
    add: [mcp_on]
    description: Enable MCP servers on this chat
  prompt_example:
    type: prompt
    prompt: prompts/example.md
    description: Insert the example prompt
  bare: prompts/other.md        # shorthand — no description possible
```

### 2. Backend — `state.rs`: payload + push

New `plugins/rhd_plugin_commands/src/state.rs` (mirrors mcp's `status.rs`,
minus the tracker — config is static):

- `pub const STATE_KEY: &str = "commands";`
- `pub const STATE_SCHEMA: &str = "commands:1";`
- `CommandStateStep` (serde `rename_all = "camelCase"`, internally tagged by
  `type` in snake_case: `chat_tags` / `message_tags` / `prompt` with
  `add`/`remove` arrays, `role`, optional per-step `description`), built from
  `ResolvedStep`.
- `CommandStateEntry { name, description: Option<String>, steps: Vec<CommandStateStep> }`
  — command `description` = first non-empty step description.
- `pub fn payload_json(registry: &CommandRegistry) -> String` — entries sorted
  by name.
- `pub async fn push_state(client: &ChatClient, registry: &CommandRegistry) -> Result<(), StateError>`
  — one `update_plugin_state` call (Json format, `commands:1`).

`plugin.rs` `run_plugin`: after `register_plugin`, before draining pending
acks, call `state::push_state`; map errors to a new
`PluginError::StatePush(String)` (fatal — same policy as MCP). Register the
module in `lib.rs`.

Unit tests: payload shape snapshot (sorted, derived description, step shapes,
bare-path → prompt step, undescribed commands omit the field).

### 3. Backend — E2E test

New `plugins/rhd_plugin_commands/tests/state_report_test.rs` (pattern:
`plugins/rhd_plugin_mcp/tests/state_report_test.rs`, reusing the commands
tests' server scaffolding from `commands_e2e_test.rs`):

- Start server, spawn `run_plugin` with a temp config (2–3 commands, one with
  description, one multi-step).
- Poll/subscribe `getPluginStates`; assert key `commands`, schema
  `commands:1`, format `json`, content parses to the expected sorted entries
  with step definitions and derived descriptions.

Validate: `mise run check-cargo`, `mise run test-cargo`.

### 4. Frontend — schemas

`frontend/src/lib/api/schemas.ts` (next to the MCP block):

- `export const COMMANDS_SCHEMA = 'commands:1';`
- `CommandStateStepSchema` — zod discriminated union on `type`:
  `chat_tags` / `message_tags` (`add: string[]`, `remove: string[]`,
  `description?`) and `prompt` (`role: string`, `description?`).
- `CommandEntrySchema` — `{ name: string, description?: string, steps: CommandStateStep[] }`.
- `CommandsPayloadSchema` — `{ commands: CommandEntry[] }`.
- Type exports following the existing convention.

### 5. Frontend — pure logic in `frontend/src/lib/commands/`

- `states.ts` — `mergeCommandEntries(states: PluginState[]): CommandEntry[]`:
  filter `schema === COMMANDS_SCHEMA`, sort by `(pluginId, key)`, parse each
  content with `CommandsPayloadSchema` (skip unparseable), concat, dedupe by
  name (first wins), sort by name.
- `filter.ts` — `filterCommands(entries: CommandEntry[], query: string): CommandEntry[]`:
  case-insensitive subsequence match on `name` (empty query → all); ranking:
  exact match > prefix match > subsequence, stable within ranks. No new deps.
- `token.ts` — `findActiveCommandToken(text, caret, names)` returning
  `{ start, end, query } | null`, implementing the faithful grammar above
  (TS mirror of `parser.rs`; code-point-based like the Rust `Vec<char>` scan).
  Marked with a comment: replaced by the WASM parser per
  [commands-parser-wasm-plan.md](commands-parser-wasm-plan.md); unit tests are
  written against the parser.rs semantics table so the swap stays honest.

Colocated unit tests: `states.test.ts` (merge/dedupe/skip-bad-payload),
`filter.test.ts` (`/exmple` → `example`, case-insensitivity, ranking, empty
query), `token.test.ts` (mirror of the parser.rs test table + dead positions:
`hello /ex`, `/unk /ex`, mid-token caret, newline separators, `/a/` trailing
slash, multibyte text).

### 6. Frontend — `CommandAutocomplete.svelte`

New presentational component in `frontend/src/lib/components/`:

- Props: `items: CommandEntry[]`, `selectedIndex: number`,
  `onSelect: (name: string) => void`.
- Renders a popup list: command name (rendered as `/name`) + muted description
  when present; nothing else (no type/fields rendering). Selected row
  highlighted; auto-scrolls the selected row into view (`scrollIntoView`
  nearest) on selection change.
- Emits `onSelect` on click. Styling follows the app's CSS variables
  (`common.module.css` patterns, like `McpStatusList.svelte`); max-height
  with overflow-y scroll.

Component test (`CommandAutocomplete.test.ts`): renders name/description,
highlighted first item, click emits select, missing description renders name
only.

### 7. Frontend — MessageInput integration

`frontend/src/lib/components/MessageInput.svelte` (keep the file well under
500 lines — logic lives in `lib/commands/` and the popup component):

- Bridge merged commands via
  `mobxObservable(() => appStore.plugins.statesWithSchema(COMMANDS_SCHEMA))` +
  `mergeCommandEntries` (same pattern as `McpStatusList.svelte`).
- Track caret position `$state` — update on `input`, `keyup`, and `click`
  (`selectionStart`), and after programmatic changes.
- Derived: `token = findActiveCommandToken(inputValue, caret, names)`,
  `items = token ? filterCommands(entries, token.query) : []`,
  `open = token && items.length > 0 && !dismissed(token)`.
- `selectedIndex` resets to 0 whenever `items` identity changes (keyed
  `$effect` or derive-by-query).
- Keydown while open (before the existing Enter handling):
  - `ArrowDown`/`ArrowUp` — `preventDefault`, move selection with wrap-around.
  - `Tab` — `preventDefault`; replace `inputValue[token.start..token.end)`
    with `/` + canonical name; place caret after; dismiss the resulting token;
    close.
  - `Escape` — `preventDefault`; dismiss current token.
  - `Space` — dismiss current token; no `preventDefault` (space is typed).
  - `Enter` — not intercepted; existing send path runs (and a successful send
    clears the input, which naturally closes the list).
- Click-outside: `svelte:window onpointerdown` while open; if the target is
  outside the input container and popup, dismiss. Textarea `blur` also
  dismisses.
- Popup rendered above the input container (relatively positioned wrapper,
  popup absolutely positioned at `bottom: 100%`).
- Click on a suggested command = same accept path as Tab.

Integration test (`MessageInput.test.ts`, mocked AppStore via context —
existing component-test pattern): typing `/` opens the full list; `/exmple`
filters to `example` case-insensitively; Up/Down move the highlight (wrap);
Tab replaces the whole token with the canonical name and no trailing space;
Space closes and types the space; Escape closes; Enter sends (queue-message
action called, list gone); click outside closes; click on item inserts;
`hello /ex` and `/unk /ex` never open the list.

Validate: in `frontend/` — `npm run check`, `npm run test`.

### 8. Docs & memory

- `plugins/rhd_plugin_commands/README.md`: `description` field (all spec
  shapes, shorthand limitation), state exposure (key/format/schema, payload
  example, push timing, fatal-on-failure).
- `plugins/README.md`: add `commands:1` to the well-known schema examples.
- `memory/features/plugins.md`: Commands Plugin section — description config,
  `commands:1` state, autocomplete behavior (product view).
- `memory/frontend/MEMORY.md` + `memory/file-structure.md`: new
  `lib/commands/` module, `CommandAutocomplete.svelte`.

## Risks & Edge Cases

- **Registry refactor surface**: `ResolvedStep` gains a field — executor and
  config tests compare steps; update fixtures (mechanical).
- **Stale states**: plugin down → state persists (last known) → suggests still
  shown; typed commands pass through as text until the plugin returns. Accepted
  (same UX as the MCPs tab "last known").
- **Caret granularity**: token logic is code-point based (parser uses
  `Vec<char>`); JS string indices are UTF-16 code units — mirror converts
  (matters only with non-BMP chars before the token).
- **Dismissal UX**: after Escape, further edits of the same token re-arm the
  list only when the token actually changes — documented as intended.
- **File size**: MessageInput grows; pure logic is externalized to keep it
  under the 500-line limit (`mise run check-large-files`).

## Success Criteria

- Plugin with described + bare + multi-step commands publishes `commands:1`;
  Plugins tab shows the state; E2E test green.
- Typing `/` in a fresh message shows sorted commands with descriptions;
  fuzzy + case-insensitive filtering works (`/exmple` → `example`).
- Up/Down/Tab/Space/Escape/click-outside/click-item behave exactly as
  specified; Enter always sends; canonical name inserted, no trailing space.
- No suggests in dead positions (`hello /ex`, `/unk /ex`).
- `mise run check-cargo`, `mise run test-cargo`, frontend `npm run check` and
  `npm run test` all pass.

## Out of Scope

- WASM-shared parser (separate plan: [commands-parser-wasm-plan.md](commands-parser-wasm-plan.md)).
- Renaming the `mcpStatus:1`-style state consumers; no store changes.
- Per-chat command gating (commands plugin is not chat-gated today).
