//! Caret-aware autocomplete analysis for slash-command tokens.
//!
//! The frontend autocomplete needs to know whether the token under the caret
//! would EXECUTE as a command once completed — suggestions must never appear
//! in dead positions (plain text, stopped parses) where the commands plugin
//! ignores a completed `/name`. This module answers that question on top of
//! [`crate::parser::parse`] — there is no second grammar to drift:
//!
//! - the token is the last `/` before `caret` with only `[A-Za-z0-9_]`
//!   between it and the caret;
//! - the text before that `/` is a live command position iff it is empty /
//!   whitespace-only, or parses entirely as a consumed chain of known
//!   commands (leading whitespace skipped, parsing stops at the first
//!   unknown or empty `/token`);
//! - the replacement range covers the `/` through the end of the word run
//!   in the full text (extends past the caret when the caret sits
//!   mid-token).
//!
//! Code-point indexing: `caret`, `start`, and `end` are indices into the
//! text's `Vec<char>` (Unicode code points) — NOT byte offsets and NOT
//! UTF-16 code units. The WASM adapter converts for JS callers.

use std::collections::HashSet;

use crate::parser;

/// The slash-command token under the caret (see [`active_token`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveToken {
    /// Char (code point) index of the leading '/' in `text`.
    pub start: usize,
    /// Char index one past the end of the `[A-Za-z0-9_]` name run
    /// (may extend past `caret` when the caret sits mid-token).
    pub end: usize,
    /// The typed span between the '/' and the caret.
    pub query: String,
}

/// True iff `c` continues a command name (mirrors `parser.rs`'s scan).
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// True iff the text before the `/` is a position where the commands plugin
/// would execute one more command: empty/whitespace-only, or entirely
/// consumed as a chain of known commands — i.e. `parser::parse` returns
/// `Some` with an empty remainder.
fn is_live_prefix(prefix: &[char], registry: &HashSet<String>) -> bool {
    if prefix.iter().all(|c| c.is_whitespace()) {
        return true;
    }
    let text: String = prefix.iter().collect();
    parser::parse(&text, registry)
        .is_some_and(|parsed| parsed.remainder.is_empty())
}

/// The slash-command token being typed at `caret` (a char/code-point index).
///
/// Returns `None` when the caret is past the end of the text, not on a
/// token, or the position is dead (`hello /ex`, `/unk /ex`, …) — positions
/// where the plugin would never execute a completed name. The token itself
/// is never checked against `registry`: it is what the user is completing,
/// partial or unknown.
///
/// # Examples
///
/// ```
/// use std::collections::HashSet;
/// use rhd_commands_parser::partial::active_token;
///
/// let registry: HashSet<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
///
/// // Live: caret on the token after a fully consumed chain.
/// let token = active_token("/a /ex", 6, &registry).unwrap();
/// assert_eq!((token.start, token.end), (3, 6));
/// assert_eq!(token.query, "ex");
///
/// // Dead: plain text before the slash — a completed name would not run.
/// assert_eq!(active_token("hello /ex", 9, &registry), None);
/// ```
pub fn active_token(text: &str, caret: usize, registry: &HashSet<String>) -> Option<ActiveToken> {
    let chars: Vec<char> = text.chars().collect();
    if caret > chars.len() {
        return None;
    }

    // Find the last `/` with only [A-Za-z0-9_] between it and the caret:
    // walk back over word chars; the first other char must be the `/`.
    let mut i = caret;
    while i > 0 && is_word_char(chars[i - 1]) {
        i -= 1;
    }
    if i == 0 || chars[i - 1] != '/' {
        return None;
    }
    let slash = i - 1;

    // The text before the `/` must be a live command position.
    if !is_live_prefix(&chars[..slash], registry) {
        return None;
    }

    // Replacement range: the `/` through the end of the word run in the FULL
    // text — extends past the caret when the caret sits mid-token.
    let mut end = caret;
    while end < chars.len() && is_word_char(chars[end]) {
        end += 1;
    }

    Some(ActiveToken {
        start: slash,
        end,
        query: chars[slash + 1..caret].iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Registry fixture matching the parser.rs tests: commands `a` and `b`.
    fn registry() -> HashSet<String> {
        ["a", "b"].iter().map(|s| s.to_string()).collect()
    }

    fn token(start: usize, end: usize, query: &str) -> Option<ActiveToken> {
        Some(ActiveToken {
            start,
            end,
            query: query.to_string(),
        })
    }

    /// Code-point length — caret/start/end indices are code-point based.
    fn cp(text: &str) -> usize {
        text.chars().count()
    }

    /// Each parser.rs test row + " /ex": live iff the parser consumed the
    /// entire prefix (empty remainder). Mirrors token.test.ts's table.
    #[test]
    fn test_parser_table_positions() {
        let cases: &[(&str, bool)] = &[
            // "hello" -> None — plain text before `/` is never a command position
            ("hello", false),
            // "/a hello" -> ["a"], "hello" — non-empty remainder
            ("/a hello", false),
            // "  \n /a" -> ["a"], "" — leading whitespace skipped, fully consumed
            ("  \n /a", true),
            // "/a/b x" -> ["a","b"], "x"
            ("/a/b x", false),
            // "/a /b" -> ["a","b"], "" — whitespace-separated chain, fully consumed
            ("/a /b", true),
            // "/a /unknown x" -> ["a"], "/unknown x" — stopped at unknown token
            ("/a /unknown x", false),
            // "/unknown /a x" -> None — first token unknown, message untouched
            ("/unknown /a x", false),
            // "/a/" -> ["a"], "/" — trailing slash is an unknown empty token
            ("/a/", false),
            // "/" -> None — lone slash is an unknown empty token
            ("/", false),
            // "/a b/c" -> ["a"], "b/c" — slash inside content is plain text
            ("/a b/c", false),
            // "/a /a x" -> ["a","a"], "x" — repeats allowed, but content remains
            ("/a /a x", false),
            // "/a  one   two " -> ["a"], "one   two"
            ("/a  one   two ", false),
            // "/a привет" -> ["a"], "привет" — char-based, not byte slicing
            ("/a привет", false),
            // "/a.x" -> ["a"], ".x" — name terminates at foreign char
            ("/a.x", false),
            // "/a- /b" -> ["a"], "- /b"
            ("/a- /b", false),
        ];

        for (prefix, live) in cases {
            let text = format!("{} /ex", prefix);
            let caret = cp(&text);
            let found = active_token(&text, caret, &registry());
            if *live {
                // The appended token starts after `prefix + ' '` and covers `/ex`.
                let slash = cp(prefix) + 1;
                assert_eq!(
                    found,
                    token(slash, slash + 3, "ex"),
                    "prefix {:?} + \" /ex\" should be live",
                    prefix
                );
            } else {
                assert_eq!(
                    found,
                    None,
                    "prefix {:?} + \" /ex\" should be dead",
                    prefix
                );
            }
        }
    }

    #[test]
    fn test_live_positions() {
        // Lone `/` at the start: empty query.
        assert_eq!(active_token("/", 1, &registry()), token(0, 1, ""));
        // Caret right after the `/`: empty query, end still covers the run.
        assert_eq!(active_token("/ex", 1, &registry()), token(0, 3, ""));
        // After a known `/a` (whitespace-separated and adjacent).
        assert_eq!(active_token("/a /ex", 6, &registry()), token(3, 6, "ex"));
        assert_eq!(active_token("/a/ex", 5, &registry()), token(2, 5, "ex"));
        assert_eq!(active_token("/a/b/ex", 7, &registry()), token(4, 7, "ex"));
        // Newline separators between commands.
        assert_eq!(active_token("/a\n/ex", 6, &registry()), token(3, 6, "ex"));
        assert_eq!(active_token("/a\r\n/ex", 7, &registry()), token(4, 7, "ex"));
        // `/a/` with the caret after the trailing slash: a fresh live token
        // (completing it — `/a/b` — executes).
        assert_eq!(active_token("/a/", 3, &registry()), token(2, 3, ""));
        // Leading whitespace before the first command.
        assert_eq!(active_token("  /a", 4, &registry()), token(2, 4, "a"));
        assert_eq!(active_token("  \n /a", 6, &registry()), token(4, 6, "a"));
        // A partial first command shows even when unknown — only the prefix
        // before the token must parse; the token is what is being completed.
        assert_eq!(active_token("/exa", 4, &registry()), token(0, 4, "exa"));
        // Fully consumed repeated commands chain into a live position.
        assert_eq!(active_token("/a /a /ex", 9, &registry()), token(6, 9, "ex"));
        // Empty prefix: tokens are detected regardless of the registry.
        let empty: HashSet<String> = HashSet::new();
        assert_eq!(active_token("/ex", 3, &empty), token(0, 3, "ex"));
    }

    #[test]
    fn test_dead_positions() {
        // Plain text before the slash.
        assert_eq!(active_token("hello /ex", 9, &registry()), None);
        // An unknown first command kills every later position.
        assert_eq!(active_token("/unk /ex", 8, &registry()), None);
        assert_eq!(active_token("/unknown /ex", 11, &registry()), None);
        // Caret before the `/`.
        assert_eq!(active_token("/ex", 0, &registry()), None);
        // No slash at all.
        assert_eq!(active_token("hello", 5, &registry()), None);
        // Caret past the end of the text.
        assert_eq!(active_token("/ex", 99, &registry()), None);
        // Multibyte (incl. non-BMP) text before the slash is plain text.
        assert_eq!(
            active_token("привет /ex", cp("привет /ex"), &registry()),
            None
        );
        assert_eq!(active_token("😀 /ex", cp("😀 /ex"), &registry()), None);
    }

    #[test]
    fn test_replacement_range_extends_past_caret() {
        // Caret mid-token: end covers the rest of the word run.
        assert_eq!(active_token("/example", 3, &registry()), token(0, 8, "ex"));
        assert_eq!(
            active_token("/a/example", 5, &registry()),
            token(2, 10, "ex")
        );
    }

    #[test]
    fn test_code_point_indices() {
        // Caret right after `a`: the token stops at the whitespace before
        // the multibyte text — all indices are code points, not bytes.
        assert_eq!(active_token("/a привет", 2, &registry()), token(0, 2, "a"));
    }
}
