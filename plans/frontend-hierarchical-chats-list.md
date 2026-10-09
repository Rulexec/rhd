# Plan: Hierarchical Chats List — sub-chat `root:` / `parent:` tags in the UI

## Summary

Render the chats sidebar as a tree based on the tags written by `rhd_plugin_sub_chat`:
`parent:<chatId>` (direct parent) and `root:<chatId>` (topmost ancestor lineage).
Roots are expandable/collapsible; the tree is collapsed by default on load and
auto-expands when a sub-chat is spawned live. Structural tags are hidden from the
chat list chips and tag-input suggestions, but remain visible in the chat header.

This is the deferred follow-up explicitly listed as out-of-scope in
[`plans/rhd-plugin-sub-chat-grand-plan.md`](rhd-plugin-sub-chat-grand-plan.md) ("Frontend
presentation of chat trees"). No backend/protocol changes — every chat summary already
carries `tags` via `listChats` / `chatCreated` / `chatUpdated` events.

## Decisions (agreed with user)

- **D1 — Session-based expansion defaults.** All roots collapsed on initial load. When a
  sub-chat is created live (`chatCreated` event while the UI is open), its ancestor chain
  auto-expands so the user sees it appear.
- **D2 — Structural tag visibility.** `parent:*`, `root:*`, `sub_chat:call:*` are hidden
  in the chat list tag chips and excluded from tag-input suggestions. They stay visible
  as chips in the chat header (ChatView unchanged for display).
- **D3 — Sorting.** Children within a parent: `id` ASC (spawn order — stable while a
  sub-chat streams). Roots: max `updatedAt` of the whole subtree DESC — an active
  sub-chat bubbles its tree to the top.
- **D4 — Session-only expansion state.** UI-only `$state` in the component; no
  localStorage.
- **D5 — Manual action wins.** Auto-expand only affects roots the user has not manually
  touched; a manual collapse of an auto-expanded root sticks until the user re-expands it.

## Tag Semantics (source of truth: `plugins/rhd_plugin_sub_chat/src/tags.rs`)

| Tag | Meaning | UI use |
|-----|---------|--------|
| `parent:<chatId>` | Direct parent link, set atomically at `createChat` | Primary hierarchy edge |
| `root:<chatId>` | Topmost ancestor; the root chat self-tags `root:<self>` on first spawn | Orphan fallback edge; never a self-loop |
| `sub_chat:call:<toolCallId>` | Tool-call → subchat link | Not parsed; only filtered from chips/suggestions |
| `paused` | Platform pause tag | Meaningful state — keep visible everywhere |

## Architecture

New **pure** module `frontend/src/lib/chatTree.ts` (parsing, tree building, flattening,
tag filtering) — unit-testable in isolation, mirroring the project's pure-helpers
convention. `ChatsListStore` gains a computed `chatTree`, an `autoExpandIds` observable
set fed by `#handleChatCreated`, and structural-tag filtering in `allTags`. `ChatList`
renders flattened rows; row markup is extracted to a new `ChatListItem.svelte` to keep
both files comfortably under the 400-line limit (ChatList.svelte is 268 today).

```mermaid
graph TD
    Chats["_chats (ChatsListStore)"] --> BT["buildChatTree (chatTree.ts)"]
    BT --> Tree["chatTree: ChatTreeNode[] (computed)"]
    Tree --> FL["flattenChatTree(nodes, expanded)"]
    Manual["manualExpanded / manualCollapsed ($state)"] --> EFF["effective expanded set"]
    Auto["autoExpandIds (store, chatCreated)"] --> EFF
    EFF --> FL
    FL --> Rows["ChatTreeRow[] depth-first"]
    Rows --> CLI["ChatList.svelte"] --> Item["ChatListItem.svelte"]

subgraph legend
    Pure["chatTree.ts = pure functions, no MobX/Svelte"]
end
```

### Tree building rules (`buildChatTree`)

1. **Root** = chat with no valid numeric `parent:<n>` tag (a root's own `root:<self>` tag
   does not make it a child of anything).
2. **Child of P** = chat whose first valid `parent:` tag points at P and P exists in the
   list. Children ordered by `id` ASC.
3. **Orphan** (parent id not in list — parent deleted): attach under the chat named by
   its `root:<R>` tag if R exists in the list and R ≠ self; otherwise promote to
   top-level. Promoted chats keep their own descendants attached (their children carry
   valid `parent:` tags pointing at them).
4. **Cycle / self-reference guards** (manual tag editing via the header TagInput can add
   arbitrary `parent:` tags): a chat is never its own ancestor; any chat whose parent
   chain loops is promoted to top-level. All walks are cycle-safe.
5. **`subtreeUpdatedAt`** = max `updatedAt` over the node and its descendants; roots are
   sorted by it DESC (D3 bubbling). Top-level ordering is otherwise identical to today's
   behavior for tag-less chats.

### Expansion model

- `effectiveExpanded = (manualExpanded ∪ store.autoExpandIds) \ manualCollapsed`
- Chevron toggle sets exactly one of the two manual sets (clearing the other), so the
  latest manual action always wins (D5).
- Store's `#handleChatCreated`: when the new chat carries a valid `parent:` tag, add all
  its ancestor ids (walked over the current `_chats` map, cycle-safe) to
  `autoExpandIds`. Ancestors only — expanding them reveals the new child. Doing this in
  the store (not the component) makes "genuinely new" robust against reconnects and
  `loadChats` refetches, which replace the `_chats` array without firing `chatCreated`.
- `clear()` is test-only today; `autoExpandIds` resets with the store.

## Implementation Steps

### Step 1 — Pure `chatTree` module + unit tests

**New file: `frontend/src/lib/chatTree.ts`**

- Types:
  - `ChatTreeNode { chat: Chat; children: ChatTreeNode[]; subtreeUpdatedAt: number }`
  - `ChatTreeRow { chat: Chat; depth: number; childCount: number }`
- Functions:
  - `parentTagId(tags: string[]): number | null` — first well-formed numeric `parent:<n>`, else null
  - `rootTagId(tags: string[]): number | null` — same for `root:<n>`
  - `isStructuralTag(tag: string): boolean` — `parent:` / `root:` / `sub_chat:call:` prefixes
  - `displayTags(tags: string[]): string[]` — filters structural tags (chip rendering)
  - `buildChatTree(chats: Chat[]): ChatTreeNode[]` — rules 1–5 above
  - `flattenChatTree(nodes: ChatTreeNode[], expanded: Set<number>): ChatTreeRow[]` — depth-first; children emitted only when the parent id is in `expanded`
  - `ancestorIds(chat: Chat, byId: Map<number, Chat>): number[]` — parent-link walk, cycle-safe, excludes the starting chat

**New file: `frontend/src/lib/chatTree.test.ts`**

- Tag-less chats produce a flat tree, root order by `updatedAt` DESC (unchanged behavior)
- A→B→C nesting: children under correct parents, `id` ASC among siblings
- `subtreeUpdatedAt` bubbling: child newer than root → root ordered by child's timestamp
- Orphan via root fallback: parent missing, `root:<R>` present and existing → attaches under R
- Orphan promoted: both parent and root missing → top-level; its own children still nest
- Root self-tag `root:<self>` does not create a self-loop
- Cycle guard: `parent:` mutual reference → both promoted to top-level, no infinite loop
- Malformed tags (`parent:abc`, `parent:`, `root:1x`) ignored
- `flattenChatTree`: collapsed hides descendants; expanded emits depth-first with correct depths; `childCount` populated
- `displayTags` filters exactly the three prefixes, keeps `paused` and user tags

### Step 2 — `ChatsListStore` changes + tests

**File: `frontend/src/stores/ChatsListStore.ts`**

- New public observable field `autoExpandIds: Set<number> = new Set()` (MobX 6
  `makeAutoObservable` treats Set fields as observable sets; public so getters stay
  reactive per store conventions)
- `#handleChatCreated`: after the existing insert logic, if `parentTagId(chat.tags)` is
  non-null → `for (const id of ancestorIds(chat, byId)) this.autoExpandIds.add(id)`
- New computed getter `get chatTree(): ChatTreeNode[]` → `buildChatTree(this._chats)`
- `allTags` getter: skip tags where `isStructuralTag(tag)` (keeps `paused` and user tags)
- `chats` getter kept unchanged (existing tests + compatibility)
- `clear()`: also reset `autoExpandIds = new Set()`

**File: `frontend/src/stores/ChatsListStore.test.ts`** — add:

- `chatTree` getter: flat for tag-less chats; nested shape for parent-tagged chats
- `autoExpandIds`: populated with the ancestor chain when a `chatCreated` event arrives
  for a chat with `parent:` (including a nested A→B→C spawn adding both A and B);
  **not** populated for root-chat creation (no `parent:` tag)
- `allTags`: excludes `parent:5` / `root:5` / `sub_chat:call:xyz`, includes `paused`
- `clear()` resets `autoExpandIds`

### Step 3 — Tree rendering in `ChatList` + `ChatListItem` extraction + tests

**New file: `frontend/src/lib/components/ChatListItem.svelte`**

- Props: `row: ChatTreeRow`, `selected: boolean`, `expanded: boolean`,
  `onChatClick: (id: number) => void`, `onToggle: (id: number) => void`
- Chevron button rendered only when `row.childCount > 0`; a fixed-width spacer otherwise
  so titles stay aligned across depths; chevron rotates (▶/▼) with `expanded`
- Accessibility: chevron is a real `<button>` with `aria-expanded` and
  `aria-label="Toggle sub-chats"`; `onclick` calls `onToggle` with `stopPropagation`
  (row click still selects the chat)
- Indentation: `padding-left: calc(var(--chat-indent) * depth)` with
  `--chat-indent: 14px` (tuned smaller under 480px)
- Collapsed parent with children: muted badge with `childCount` next to the title
- Tag chips rendered from `displayTags(row.chat.tags)` — same `slice(0, 2)` + overflow
  count logic as today
- Title/timestamp/selection styling moved as-is from the current row markup

**File: `frontend/src/lib/components/ChatList.svelte`**

- Bridge new observables: `chatTreeGetter = mobxObservable(() => chatsListStore.chatTree)`
  and `autoExpandGetter = mobxObservable(() => chatsListStore.autoExpandIds)`
- Replace the flat `{#each chats as chat}` with `{#each rows as row (row.chat.id)}` →
  `<ChatListItem .../>`
- Expansion state: `let manualExpanded = $state(new Set<number>())`,
  `let manualCollapsed = $state(new Set<number>())`;
  `effectiveExpanded = $derived(new Set([...manualExpanded, ...autoExpand].filter(id => !manualCollapsed.has(id))))`
- `rows = $derived(flattenChatTree(tree, effectiveExpanded))`
- `toggle(id)`: if effectively expanded → add to `manualCollapsed`, delete from
  `manualExpanded`; else the reverse
- Header/footer (New Chat, Delete All, loading/empty/error states) untouched

**File: `frontend/src/lib/components/ChatList.test.ts`** — extend (harness pattern
unchanged; the mock store gains `chatTree` getter + `autoExpandIds` set):

- Tag-less chats render exactly as before (regression: titles, delete-all, selection)
- Sub-chat hidden when parent collapsed; visible after chevron click; hidden again after
  second click
- Collapsed parent shows the child-count badge
- Store-provided `autoExpandIds` renders the tree expanded without any click
- Structural tags (`parent:1`, `root:1`, `sub_chat:call:x`) not rendered as chips in the
  list; user tags still rendered

**No changes**: `ChatView.svelte` (header keeps showing all tags verbatim — D2; it
already consumes `allTags` for suggestions, which the store now filters).

### Step 4 — Checks

- `npm --prefix frontend run check` (svelte-check)
- `npm --prefix frontend run test` (vitest)
- Verify no touched file exceeds 400 lines (`ChatList.svelte`, `ChatListItem.svelte`,
  `ChatsListStore.ts`, `chatTree.ts` + their tests)

### Step 5 — Memory docs

- `memory/features/chat.md` — extend "Chat List" section: hierarchical rendering,
  expand/collapse semantics (collapsed on load, auto-expand on live spawn, manual action
  wins), structural tags hidden in list/suggestions but visible in the chat header,
  orphan grouping (root fallback → top-level promotion)
- `memory/frontend/MEMORY.md` — add `chatTree.ts` and `ChatListItem.svelte` to the file
  structure listing

## Risks & Mitigations

- **Manually added structural tags** (header TagInput lets users type `parent:5`) can
  create cycles or dangling links → cycle-safe walks + orphan promotion make the worst
  case "promoted to top-level". Optional follow-up (out of scope): validate in TagInput.
- **Ordering change vs. habit**: subtree bubbling (D3) means a streaming sub-chat holds
  its tree at the top — accepted by user; tag-less chats behave exactly as before.
- **MobX observable Set inference**: `makeAutoObservable` handles Set fields, but the
  store tests must assert reactivity (adding an id updates a derived consumer) — covered
  by the new store tests.
- **`chatUpdated` tag races**: a sub-chat gets `paused` removed shortly after creation;
  tag churn re-runs `chatTree` via the computed getter — cheap (O(n) over chats), no
  action needed.

## Success Criteria

1. Chats without `parent:` tags render and sort exactly as today (flat, `updatedAt` DESC).
2. Sub-chat trees render indented under their parents; collapsed on initial load.
3. A sub-chat spawned live auto-expands its ancestor chain and is immediately visible.
4. Chevron toggle works; manual expand/collapse wins over auto-expand until the next
   manual action on that root.
5. Structural tags hidden from chat list chips and tag suggestions; still shown in the
  chat header.
6. Orphaned sub-chats (deleted parent) group under the root chat when it exists,
   otherwise render top-level; cycles never hang or duplicate nodes.
7. `npm --prefix frontend run check` and `npm --prefix frontend run test` pass; no
   touched file over 400 lines.
