# Commands Parser WASM Plan

Compile the commands plugin's parser to WebAssembly and use it on the
frontend, so slash-command trigger/grammar logic always stays in sync with the
plugin's real parsing — one source of truth in Rust.

Companion plan: [commands-autocomplete-plan.md](commands-autocomplete-plan.md)
— ships the autocomplete feature with a TS mirror of the parser grammar behind
a stable interface. This plan replaces that mirror with the actual Rust code.

## Goal

- Extract the pure parser out of `rhd_plugin_commands` into a zero-dependency
  shared crate.
- Add the caret-aware `active_token` API (used for autocomplete triggering) to
  that crate, next to `parse`, so grammar rules live in exactly one place.
- Compile it to WASM via wasm-bindgen, commit the build artifact into the
  frontend, and swap `frontend/src/lib/commands/token.ts` to call it.
- Keep the existing unit tests (parser semantics table) running against the
  WASM-backed implementation.

## Current State

- `plugins/rhd_plugin_commands/src/parser.rs` is deliberately pure and
  I/O-free (`std` only: `HashSet`, `String`, `Vec<char>`) — an ideal WASM
  candidate. Its semantics: leading run of `/name` commands (adjacent or
  whitespace-separated), stops at the first unknown token, everything after is
  verbatim text.
- The plugin crate as a whole cannot target `wasm32` (tokio, ws,
  rhd_chat_client deps) — only the parser module can go.
- The frontend (autocomplete plan) defines `findActiveCommandToken(text,
  caret, names)` in TS with a test table mirrored from `parser.rs` tests.

## Architecture

```mermaid
flowchart TD
  A[rhd_commands_parser crate] --> B[cargo test native]
  A --> C[wasm-pack build with wasm feature]
  C --> D[Committed pkg artifact in frontend/src/lib/wasm]
  D --> E[lib/commands/token.ts adapter]
  E --> F[MessageInput autocomplete]
  A --> G[rhd_plugin_commands depends on crate]
```

### Shared crate: `packages/rhd_commands_parser`

- Workspace member, zero dependencies, pure `std`.
- Moves `parser.rs` (+ its tests) verbatim; `rhd_plugin_commands` re-exports it
  (`pub use rhd_commands_parser as parser;`) so `crate::parser::parse`,
  doctests, and executor usage keep their paths.
- New `partial.rs` — caret-aware autocomplete analysis built ON TOP of
  `parse` (not a second grammar):

```rust
pub struct ActiveToken {
    /// Char (code point) index of the leading '/' in `text`.
    pub start: usize,
    /// Char index one past the end of the [A-Za-z0-9_] name run
    /// (may extend past `caret` when the caret sits mid-token).
    pub end: usize,
    /// The typed name between '/' and the caret.
    pub query: String,
}

/// The slash-token under the caret, if the caret sits in a position where
/// the commands plugin would execute a command.
pub fn active_token(
    text: &str,
    caret: usize,              // char index
    registry: &HashSet<String>,
) -> Option<ActiveToken>;
```

  Rules (as specified in the autocomplete plan): last `/` before the caret
  with only `[A-Za-z0-9_]` between it and the caret; the text before that `/`
  is a valid position iff empty/whitespace-only or `parse(prefix, registry)`
  yields `Some` with an empty remainder. Unit tests mirror + extend the
  `token.ts` test table (dead positions, mid-token caret, wraparound cases).

### WASM surface

- Optional `wasm` feature on the same crate: adds `wasm-bindgen` as an
  optional dependency and a `#[cfg(feature = "wasm")]` `wasm exports` module
  exposing `active_token(text, caret, names) -> ActiveTokenJs | undefined`
  (camelCase fields). One crate, no separate wrapper crate; the plugin build
  never enables the feature.
- Build: `wasm-pack build packages/rhd_commands_parser --features wasm
  --target web` with `--out-dir` pointing at
  `frontend/src/lib/wasm/commands-parser/`. The generated pkg (JS glue +
  `.wasm`) is **committed**, so the frontend toolchain never needs Rust.

### Frontend wiring

- `mise.toml`: new task `build-commands-wasm` running the wasm-pack build
  above (requires `rustup target add wasm32-unknown-unknown` and `wasm-pack`;
  documented in the task description and frontend README).
- `frontend/src/lib/commands/token.ts` becomes an adapter over the wasm
  module:
  - Loads eagerly at startup: `main.ts` awaits `ensureParserLoaded()` before
    mount (default-export `init` accepts a `BufferSource`, so vitest/JSdom can
    pass bytes read from disk instead of `fetch` — see Testing).
  - Converts between JS UTF-16 indices and the crate's code-point indices
    (`Array.from(text)` mapping — mirrors what the TS implementation already
    had to do).
  - Exports the SAME `findActiveCommandToken(text, caret, names)` signature —
    `MessageInput` does not change.
- The TS grammar mirror implementation is deleted; `token.test.ts` keeps
  running unchanged against the wasm-backed adapter (it was written against
  the parser.rs semantics table in the autocomplete plan — this is the sync
  guarantee).

## Implementation Steps

1. **Extract crate** `packages/rhd_commands_parser` (workspace member, zero
   deps): move `parser.rs` + tests; add `partial.rs` with `ActiveToken` /
   `active_token` + tests; plugin depends on it and re-exports as `parser`.
   `mise run check-cargo` + `mise run test-cargo` green (existing plugin tests
   and doctests prove path compatibility).
2. **WASM feature + build**: `wasm` feature with wasm-bindgen exports; mise
   task `build-commands-wasm`; commit the built pkg into
   `frontend/src/lib/wasm/commands-parser/`.
3. **Frontend swap**: eager `ensureParserLoaded()` in `main.ts`; rewrite
   `token.ts` as the wasm adapter (same exported signature, UTF-16 ↔ code
   point conversion); delete the TS grammar implementation; `token.test.ts`
   passes against wasm.
4. **Vitest wiring**: jsdom cannot `fetch` the `.wasm`; the test setup (or the
   loader itself, when `import.meta.env.MODE === 'test'`) reads
   `commands_parser_bg.wasm` from disk and passes the bytes to `init`.
   If passing bytes proves awkward, fallback: `assetsInclude` + URL import in
   vitest config. Verify `npm run test` and `npm run check` in `frontend/`.
5. **Docs**: crate README (regeneration instructions: run the mise task after
   ANY parser change — the committed artifact is the sync point);
   `plugins/rhd_plugin_commands/README.md` pointer; memory updates
   (`file-structure.md`, `features/plugins.md`, `frontend/MEMORY.md`).

## Risks & Edge Cases

- **Stale committed artifact**: parser changes without regenerating → silent
  drift. Mitigations: mise task + README rule ("change parser → run
  `build-commands-wasm`") + behavior tests that exercise the artifact
  (drift in the tested table is caught).
- **WASM loading under vitest**: known friction (fetch in jsdom); mitigations
  specified in step 4; worst case those tests run under `environment: 'node'`.
- **Index semantics**: crate speaks code points, JS speaks UTF-16 code units;
  the adapter converts. Differences only appear with non-BMP chars before the
  token — covered by a test with an emoji-prefixed input.
- **Startup ordering**: adapter throws a clear error if used before load;
  eager load in `main.ts` makes that unreachable in practice.
- **Toolchain onboarding**: frontend devs don't need Rust as long as the
  artifact is committed; only parser changes require the wasm toolchain.

## Success Criteria

- `packages/rhd_commands_parser` is dependency-free; plugin and WASM build
  both consume it; all existing plugin tests pass unchanged.
- `frontend/src/lib/commands/token.ts` calls the wasm module; the semantics
  test table passes against it; the TS mirror is gone.
- `mise run check-cargo`, `mise run test-cargo`, `build-commands-wasm`
  idempotent (rebuild produces no diff), frontend `npm run check` /
  `npm run test` green.
- Autocomplete behavior identical to the TS-mirror version (manual smoke:
  type `/`, filter, Tab-accept, dead positions stay dead).
