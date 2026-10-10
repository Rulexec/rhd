/**
 * Active slash-token detection for command autocomplete.
 *
 * Adapter over the commands plugin's real parser compiled to WASM
 * (frontend/src/lib/wasm/commands-parser, built from
 * packages/rhd_commands_parser via `mise run build-commands-wasm` — see
 * plans/commands-parser-wasm-plan.md), so the frontend grammar can never
 * drift from the plugin's. The exported `findActiveCommandToken`
 * signature is the stable seam; its unit tests mirror the parser.rs
 * semantics table to keep the committed artifact honest.
 *
 * The module must be loaded before use: `main.ts` awaits
 * `ensureParserLoaded()` before mounting; vitest suites do the same in a
 * `beforeAll` (jsdom cannot fetch the `.wasm`, so the loader reads the
 * bytes from disk and passes them to the glue's `init`).
 *
 * Semantics (unchanged from the former TS mirror): the token is the last
 * `/` before the caret with only `[A-Za-z0-9_]` between it and the caret;
 * the position before it is live iff the parser consumes the entire
 * prefix as known commands; the replacement range covers the `/` through
 * the end of the word run (extends past a mid-token caret).
 *
 * Code-point indexing: the parser scans code points, but JS string
 * indices are UTF-16 code units. `caret`, `start` and `end` are
 * CODE-POINT indices into `text` throughout — callers must convert
 * UTF-16 selection indices (non-BMP characters before the token make the
 * two differ).
 */

import init, { active_token } from '../wasm/commands-parser/rhd_commands_parser.js';

/** The slash command token under the caret, if the caret is in a live position. */
export interface ActiveCommandToken {
  /** Code-point index of the token's `/`. */
  start: number;
  /** Code-point index one past the token's word run (may extend past the caret). */
  end: number;
  /** The typed span between the `/` and the caret. */
  query: string;
}

/** Set once the wasm module has been instantiated. */
let loaded = false;
/** Cached load so serial/concurrent `ensureParserLoaded()` calls init once. */
let loadPromise: Promise<void> | undefined;

/**
 * Instantiate the commands parser wasm module. Idempotent: the first call
 * loads, every call awaits the same promise. In the browser the glue's
 * no-arg `init()` resolves the sibling `.wasm` via import.meta.url; under
 * vitest (`import.meta.env.MODE === 'test'`, dead-code-eliminated by
 * `vite build`) the bytes are read from disk instead — jsdom cannot fetch
 * them — and passed to `init` (it accepts a `BufferSource`).
 */
export async function ensureParserLoaded(): Promise<void> {
  loadPromise ??= loadParser();
  await loadPromise;
}

async function loadParser(): Promise<void> {
  if (import.meta.env.MODE === 'test') {
    // vitest: jsdom cannot fetch the .wasm; read the bytes from disk
    // instead (vitest provides import.meta.dirname) and pass them to the
    // glue's init, which accepts a BufferSource. vite build replaces
    // import.meta.env.MODE statically, so this branch (and its node
    // imports) is dead-code-eliminated from the browser bundle.
    const { readFileSync } = await import('node:fs');
    const { join } = await import('node:path');
    const wasmPath = join(
      import.meta.dirname,
      '../wasm/commands-parser/rhd_commands_parser_bg.wasm'
    );
    await init(readFileSync(wasmPath));
  } else {
    await init();
  }
  loaded = true;
}

/**
 * Find the slash command token being typed at `caret` (a code-point index).
 * Returns null when the caret is not on a token or the position is dead
 * (`hello /ex`, `/unk /ex`, …) — positions where the plugin would never
 * execute a completed name. The token itself is never checked against
 * `names`: it is what the user is completing, partial or unknown.
 *
 * Throws if called before `ensureParserLoaded()` resolves — `main.ts`
 * loads eagerly before mount, so this is unreachable in the app.
 */
export function findActiveCommandToken(
  text: string,
  caret: number,
  names: string[]
): ActiveCommandToken | null {
  if (!loaded) {
    throw new Error(
      'commands parser wasm not loaded — await ensureParserLoaded() before calling findActiveCommandToken'
    );
  }
  const token = active_token(text, caret, names);
  if (token === undefined) return null;
  // Copy the values off the wasm handle and free it immediately.
  const plain: ActiveCommandToken = {
    start: token.start,
    end: token.end,
    query: token.query
  };
  token.free();
  return plain;
}
