import { describe, it, expect, beforeAll } from 'vitest';
import { findActiveCommandToken, ensureParserLoaded } from './token.js';

// The adapter is backed by the committed wasm artifact; load it once
// before the semantics table runs (jsdom cannot fetch the .wasm).
beforeAll(async () => {
  await ensureParserLoaded();
});

/**
 * Unit tests for active slash-token detection, mirroring the parser.rs test
 * table (plugins/rhd_plugin_commands/src/parser.rs, `mod tests` — registry
 * fixture `a` and `b`) plus the dead/live positions from
 * plans/commands-autocomplete-plan.md ("Trigger rule").
 *
 * Each parser.rs row maps to: typing ` /ex` after the parser's input is
 * live iff the parser consumed the entire prefix (empty remainder).
 */

/** Registry fixture matching the parser.rs tests: commands `a` and `b`. */
const NAMES = ['a', 'b'];

/** Code-point length — caret/start/end indices are code-point based. */
function cp(text: string): number {
  return Array.from(text).length;
}

describe('findActiveCommandToken (parser.rs table mirror)', () => {
  const cases: { comment: string; prefix: string; live: boolean }[] = [
    // "hello" -> None — plain text before `/` is never a command position
    { comment: 'plain text', prefix: 'hello', live: false },
    // "/a hello" -> ["a"], "hello" — non-empty remainder
    { comment: 'command with content', prefix: '/a hello', live: false },
    // "  \n /a" -> ["a"], "" — leading whitespace skipped, fully consumed
    { comment: 'leading whitespace', prefix: '  \n /a', live: true },
    // "/a/b x" -> ["a","b"], "x"
    { comment: 'adjacent commands with content', prefix: '/a/b x', live: false },
    // "/a /b" -> ["a","b"], "" — whitespace-separated chain, fully consumed
    { comment: 'whitespace-separated commands', prefix: '/a /b', live: true },
    // "/a /unknown x" -> ["a"], "/unknown x" — stopped at unknown token
    { comment: 'unknown token halts and survives verbatim', prefix: '/a /unknown x', live: false },
    // "/unknown /a x" -> None — first token unknown, message untouched
    { comment: 'first token unknown', prefix: '/unknown /a x', live: false },
    // "/a/" -> ["a"], "/" — trailing slash is an unknown empty token
    { comment: 'trailing slash empty name', prefix: '/a/', live: false },
    // "/" -> None — lone slash is an unknown empty token
    { comment: 'lone slash', prefix: '/', live: false },
    // "/a b/c" -> ["a"], "b/c" — slash inside content is plain text
    { comment: 'slash inside content', prefix: '/a b/c', live: false },
    // "/a /a x" -> ["a","a"], "x" — repeats allowed, but content remains
    { comment: 'repeated command with content', prefix: '/a /a x', live: false },
    // "/a  one   two " -> ["a"], "one   two"
    { comment: 'preserves remainder internals', prefix: '/a  one   two ', live: false },
    // "/a привет" -> ["a"], "привет" — char-based, not byte slicing
    { comment: 'multibyte content', prefix: '/a привет', live: false },
    // "/a.x" -> ["a"], ".x" — name terminates at foreign char
    { comment: 'name terminates at foreign char', prefix: '/a.x', live: false },
    // "/a- /b" -> ["a"], "- /b"
    { comment: 'name terminates at dash', prefix: '/a- /b', live: false }
  ];

  for (const { comment, prefix, live } of cases) {
    it(`should treat \`${prefix}\` + " /ex" as ${live ? 'live' : 'dead'} (${comment})`, () => {
      const text = `${prefix} /ex`;
      const token = findActiveCommandToken(text, cp(text), NAMES);
      if (live) {
        // The appended token starts after `prefix + ' '` and covers `/ex`.
        const slash = cp(prefix) + 1;
        expect(token).toEqual({ start: slash, end: slash + 3, query: 'ex' });
      } else {
        expect(token).toBe(null);
      }
    });
  }

  it('should chain repeated commands when nothing else remains ("/a /a /ex")', () => {
    const text = '/a /a /ex';
    expect(findActiveCommandToken(text, cp(text), NAMES)).toEqual({ start: 6, end: 9, query: 'ex' });
  });
});

describe('findActiveCommandToken (live positions)', () => {
  it('should return an empty-query token for a lone `/` at the start', () => {
    expect(findActiveCommandToken('/', 1, NAMES)).toEqual({ start: 0, end: 1, query: '' });
  });

  it('should return an empty-query token mid-text after a known command', () => {
    expect(findActiveCommandToken('/ex', 1, NAMES)).toEqual({ start: 0, end: 3, query: '' });
  });

  it('should accept `/a /ex` after a known `/a`', () => {
    expect(findActiveCommandToken('/a /ex', 6, NAMES)).toEqual({ start: 3, end: 6, query: 'ex' });
  });

  it('should accept `/a/ex` adjacent after a known `/a`', () => {
    expect(findActiveCommandToken('/a/ex', 5, NAMES)).toEqual({ start: 2, end: 5, query: 'ex' });
  });

  it('should accept `/a/b/ex` after a known adjacent chain', () => {
    expect(findActiveCommandToken('/a/b/ex', 7, NAMES)).toEqual({ start: 4, end: 7, query: 'ex' });
  });

  it('should accept newline separators between commands', () => {
    expect(findActiveCommandToken('/a\n/ex', 6, NAMES)).toEqual({ start: 3, end: 6, query: 'ex' });
    expect(findActiveCommandToken('/a\r\n/ex', 7, NAMES)).toEqual({ start: 4, end: 7, query: 'ex' });
  });

  it('should treat `/a/` with the caret after the trailing slash as a fresh token', () => {
    // The trailing slash is a live position: completing it (`/a/b`) executes.
    expect(findActiveCommandToken('/a/', 3, NAMES)).toEqual({ start: 2, end: 3, query: '' });
  });

  it('should accept leading whitespace before the first command', () => {
    expect(findActiveCommandToken('  /a', 4, NAMES)).toEqual({ start: 2, end: 4, query: 'a' });
    expect(findActiveCommandToken('  \n /a', 6, NAMES)).toEqual({ start: 4, end: 6, query: 'a' });
  });

  it('should show a partial first command (`/exa`) even when unknown', () => {
    // Only the prefix before the token must parse; the typed token is being completed.
    expect(findActiveCommandToken('/exa', 4, NAMES)).toEqual({ start: 0, end: 4, query: 'exa' });
  });

  it('should detect tokens regardless of the names registry when the prefix is empty', () => {
    expect(findActiveCommandToken('/ex', 3, [])).toEqual({ start: 0, end: 3, query: 'ex' });
  });
});

describe('findActiveCommandToken (dead positions)', () => {
  it('should return null for `hello /ex` (plain text before the slash)', () => {
    expect(findActiveCommandToken('hello /ex', 9, NAMES)).toBe(null);
  });

  it('should return null for `/unk /ex` with known names', () => {
    expect(findActiveCommandToken('/unk /ex', 8, NAMES)).toBe(null);
    expect(findActiveCommandToken('/unknown /ex', 11, NAMES)).toBe(null);
  });

  it('should return null when the caret is before the `/`', () => {
    expect(findActiveCommandToken('/ex', 0, NAMES)).toBe(null);
  });

  it('should return null when there is no slash at all', () => {
    expect(findActiveCommandToken('hello', 5, NAMES)).toBe(null);
  });
});

describe('findActiveCommandToken (replacement range)', () => {
  it('should extend the end past a mid-token caret (`/ex|ample`)', () => {
    expect(findActiveCommandToken('/example', 3, NAMES)).toEqual({ start: 0, end: 8, query: 'ex' });
  });

  it('should extend the end past a mid-token caret after a known command', () => {
    expect(findActiveCommandToken('/a/example', 5, NAMES)).toEqual({ start: 2, end: 10, query: 'ex' });
  });
});

describe('findActiveCommandToken (code-point handling)', () => {
  it('should stop the token at whitespace before multibyte text (`/a привет`)', () => {
    const text = '/a привет';
    // Caret right after `a` — a code-point index into the full text.
    expect(findActiveCommandToken(text, 2, NAMES)).toEqual({ start: 0, end: 2, query: 'a' });
  });

  it('should return null when multibyte text precedes the slash', () => {
    expect(findActiveCommandToken('привет /ex', cp('привет /ex'), NAMES)).toBe(null);
    // Non-BMP characters exercise the code-point (vs UTF-16) scan too.
    expect(findActiveCommandToken('😀 /ex', cp('😀 /ex'), NAMES)).toBe(null);
  });

  it('should return null for out-of-range carets', () => {
    expect(findActiveCommandToken('/ex', -1, NAMES)).toBe(null);
    expect(findActiveCommandToken('/ex', 99, NAMES)).toBe(null);
  });
});
