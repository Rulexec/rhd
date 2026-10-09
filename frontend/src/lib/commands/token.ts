/**
 * Active slash-token detection for command autocomplete.
 *
 * Faithful TS mirror of the plugin parser grammar
 * (plugins/rhd_plugin_commands/src/parser.rs): the plugin executes only the
 * leading run of commands, so suggestions appear only where a completed
 * command name would actually execute:
 *
 * - the token is the last `/` before the caret with only `[A-Za-z0-9_]`
 *   between it and the caret;
 * - the text before that `/` is a live command position iff it is empty /
 *   whitespace-only, or parses entirely as a consumed chain of known
 *   commands (leading whitespace skipped, `[A-Za-z0-9_]+` names, parsing
 *   stops at the first unknown or empty `/token`);
 * - the replacement range covers the `/` through the end of the word run in
 *   the full text (extends past the caret when the caret sits mid-token).
 *
 * FUTURE REPLACEMENT: per plans/commands-parser-wasm-plan.md this module is
 * replaced by the commands plugin's real Rust parser compiled to WASM, so
 * the frontend grammar can never drift from the plugin's. The exported
 * `findActiveCommandToken` signature is the stable seam; its unit tests
 * mirror the parser.rs semantics table to keep the swap honest.
 *
 * Code-point indexing: the Rust parser scans `Vec<char>`, but JS string
 * indices are UTF-16 code units. `text` is split into code points via
 * `Array.from`, and `caret`, `start` and `end` are CODE-POINT indices into
 * `text` throughout — callers must convert UTF-16 selection indices
 * (non-BMP characters before the token make the two differ).
 */

/** Command name characters, mirroring Rust's `[A-Za-z0-9_]` scan. */
const WORD_CHAR = /[A-Za-z0-9_]/;

/** Mirrors Rust's `char::is_whitespace` closely enough for separators. */
const WHITESPACE_CHAR = /\s/;

/** `undefined` (out of range in `noUncheckedIndexedAccess` builds) never matches. */
function isWordChar(ch: string | undefined): boolean {
  return ch !== undefined && WORD_CHAR.test(ch);
}

function isWhitespace(ch: string | undefined): boolean {
  return ch !== undefined && WHITESPACE_CHAR.test(ch);
}

/**
 * True iff `chars` parses entirely as a consumed chain of known commands —
 * the equivalent of Rust `parse(prefix, names)` returning a non-empty
 * invocation list with an empty remainder: leading whitespace is skipped,
 * names are `[A-Za-z0-9_]+`, parsing stops at the first unknown or empty
 * `/token`, and anything left over (plain text, a stopped token) fails.
 */
function isConsumedCommandChain(chars: string[], names: ReadonlySet<string>): boolean {
  let i = 0;
  let invocations = 0;
  for (;;) {
    // 1. skip any whitespace before the next token
    while (i < chars.length && isWhitespace(chars[i])) i++;
    if (i >= chars.length) return invocations > 0; // consumed everything
    if (chars[i] !== '/') return false; // plain-text remainder starts here

    // 2. read the command name: [A-Za-z0-9_]+
    let j = i + 1;
    while (j < chars.length && isWordChar(chars[j])) j++;
    const name = chars.slice(i + 1, j).join('');

    // 3. empty or unknown name -> the chain does not consume the prefix
    if (name === '' || !names.has(name)) return false;

    invocations++;
    i = j; // continue right after the name
  }
}

/** The slash command token under the caret, if the caret is in a live position. */
export interface ActiveCommandToken {
  /** Code-point index of the token's `/`. */
  start: number;
  /** Code-point index one past the token's word run (may extend past the caret). */
  end: number;
  /** The typed span between the `/` and the caret. */
  query: string;
}

/**
 * Find the slash command token being typed at `caret` (a code-point index).
 * Returns null when the caret is not on a token or the position is dead
 * (`hello /ex`, `/unk /ex`, …) — positions where the plugin would never
 * execute a completed name. The token itself is never checked against
 * `names`: it is what the user is completing, partial or unknown.
 */
export function findActiveCommandToken(
  text: string,
  caret: number,
  names: string[]
): ActiveCommandToken | null {
  const chars = Array.from(text);
  if (caret < 0 || caret > chars.length) return null;

  // Find the last `/` with only [A-Za-z0-9_] between it and the caret:
  // walk back over word chars; the first other char must be the `/`.
  let slash = caret - 1;
  while (slash >= 0 && isWordChar(chars[slash])) slash--;
  if (slash < 0 || chars[slash] !== '/') return null;

  // The text before the `/` must be a live command position: empty /
  // whitespace-only, or a fully consumed chain of known commands.
  const prefix = chars.slice(0, slash);
  const known = new Set(names);
  if (!prefix.every(isWhitespace) && !isConsumedCommandChain(prefix, known)) return null;

  // Replacement range: the `/` through the end of the word run in the FULL
  // text — extends past the caret when the caret sits mid-token.
  let end = caret;
  while (end < chars.length && isWordChar(chars[end])) end++;

  return {
    start: slash,
    end,
    query: chars.slice(slash + 1, caret).join('')
  };
}
