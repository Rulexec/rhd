# rhd_commands_parser

Shared, dependency-free parser for RHD slash-commands — the **single source
of truth** for the slash-command grammar, consumed by:

- `rhd_plugin_commands` (native): re-exports this crate as its `parser`
  module and runs the executor on top of `parse`.
- the frontend autocomplete: this crate compiled to WebAssembly (see the
  `wasm` feature below), so the frontend's trigger/grammar logic can never
  drift from what the plugin actually executes.

Zero runtime dependencies (pure `std`); `wasm-bindgen` is an optional
dependency behind the `wasm` feature and never enters the native build.

## API

### `parser::parse(content, registry) -> Option<ParsedCommands>`

Extracts the leading run of `/name` command invocations from a message:
whitespace between commands is optional, a command name is the longest
`[A-Za-z0-9_]` run after `/`, parsing stops at the first unknown (or empty)
`/token` — its raw text and everything after it become the message content
verbatim. Returns `None` when the message carries no recognized command.

### `partial::active_token(text, caret, registry) -> Option<ActiveToken>`

Caret-aware autocomplete analysis built ON TOP of `parse` (no second
grammar). Returns the slash token being typed at `caret`:

- the token is the last `/` before `caret` with only `[A-Za-z0-9_]` between
  it and the caret;
- the text before that `/` is a live command position iff it is empty /
  whitespace-only, or parses entirely as a consumed chain of known commands
  (`parse` returns `Some` with an empty remainder);
- the replacement range (`start`..`end`) covers the `/` through the end of
  the word run in the full text — `end` extends past `caret` when the caret
  sits mid-token.

**Index contract: `caret`, `start`, and `end` are char (Unicode code point)
indices, NOT byte offsets and NOT UTF-16 code units.** JS callers must
convert UTF-16 selection indices (non-BMP characters before the token make
the two differ).

## WASM build (the regeneration rule)

The compiled artifact is **committed** at
`frontend/src/lib/wasm/commands-parser/` so the frontend toolchain never
needs Rust.

> **Change anything in this crate → run `mise run build-commands-wasm` and
> commit the regenerated artifact in the same change.** The committed pkg is
> the sync point; forgetting to regenerate silently drifts the frontend.

The task runs:

```bash
wasm-pack build packages/rhd_commands_parser --target web \
  --out-dir ../../frontend/src/lib/wasm/commands-parser --features wasm
```

(wasm-pack ≥ 0.15: its own flags must come *before* `--features`, else the
passthrough swallows `--target web` and it tries `rustup target add web`.)

JS surface (wasm-bindgen preserves snake_case names):

- `active_token(text, caret, names) -> ActiveTokenJs | undefined`
- `ActiveTokenJs` with readonly `start: number`, `end: number`,
  `query: string` (code-point indices, see the contract above)
- default export `init(input?)` — accepts a `URL`, `RequestInfo`,
  `Response`, **`BufferSource`**, or `WebAssembly.Module` (tests can pass
  bytes read from disk instead of `fetch`); `initSync(bytes)` also exists.

## Toolchain prerequisites

Only needed when changing this crate (the committed artifact means frontend
development needs no Rust):

```bash
rustup target add wasm32-unknown-unknown
brew install wasm-pack   # or: cargo install wasm-pack
```

`wasm-pack` fetches a matching `wasm-bindgen-cli` into its own cache on
first use — no separate install.

## Testing

```bash
cargo test -p rhd_commands_parser
```

`parser.rs` carries the grammar semantics table; `partial.rs` mirrors the
frontend `token.test.ts` table (dead/live positions, mid-token carets,
newline separators, multibyte text) on top of it.
