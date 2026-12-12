//! Byte-exact JSON span extraction for completions (`messages[]`, `tools`) and
//! Decisions (`state`, `questions`) request bodies.
//!
//! Pairs with [`crate::logging::template`] (re-exported here) to store each
//! unique JSON slice once in `blobs` and reconstruct original HTTP bodies
//! byte-for-byte.

pub use crate::logging::template::{
    decode_template, encode_raw_fallback, encode_span_template, TEMPLATE_TAG_RAW,
    TEMPLATE_TAG_SPANS,
};

/// Which part of a completions request body a byte span covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionsSpanKind {
    /// Element `index` inside top-level `"messages": [...]`.
    Message(usize),
    /// The whole value of top-level `"tools": [...]`.
    Tools,
}

/// Which part of a Decisions request body a byte span covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionSpanKind {
    State,
    Questions,
}

/// One extracted byte span `[start..end)` inside a raw request body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteSpan<K> {
    pub start: usize,
    pub end: usize,
    pub kind: K,
}

/// Extracts exact byte spans for top-level `"messages"` elements and top-level
/// `"tools"` array from a completions JSON object.
///
/// Returns `None` if `raw` is not valid UTF-8, not a single JSON object, has
/// duplicate `"messages"` / `"tools"` keys, or has no `"messages"` array.
/// Spans are returned in strictly ascending, non-overlapping byte order.
pub fn extract_completions_spans(raw: &[u8]) -> Option<Vec<ByteSpan<CompletionsSpanKind>>> {
    let text = std::str::from_utf8(raw).ok()?;
    let mut scanner = JsonScanner::new(raw, text);
    scanner.skip_ws();
    scanner.expect_byte(b'{')?;
    scanner.skip_ws();

    let mut spans = Vec::new();
    let mut seen_messages = false;
    let mut seen_tools = false;

    if scanner.peek() != Some(b'}') {
        loop {
            scanner.skip_ws();
            let key = scanner.read_key()?;
            scanner.skip_ws();
            scanner.expect_byte(b':')?;
            scanner.skip_ws();

            match key.as_str() {
                "messages" => {
                    if seen_messages {
                        return None;
                    }
                    seen_messages = true;
                    scanner.expect_byte(b'[')?;
                    scanner.skip_ws();
                    let mut idx = 0usize;
                    if scanner.peek() != Some(b']') {
                        loop {
                            let (start, end) = scanner.skip_value()?;
                            spans.push(ByteSpan {
                                start,
                                end,
                                kind: CompletionsSpanKind::Message(idx),
                            });
                            idx += 1;
                            scanner.skip_ws();
                            match scanner.peek() {
                                Some(b',') => scanner.pos += 1,
                                Some(b']') => break,
                                _ => return None,
                            }
                        }
                    }
                    scanner.expect_byte(b']')?;
                }
                "tools" => {
                    if seen_tools {
                        return None;
                    }
                    seen_tools = true;
                    let (start, end) = scanner.skip_value()?;
                    if raw[start] == b'[' {
                        spans.push(ByteSpan {
                            start,
                            end,
                            kind: CompletionsSpanKind::Tools,
                        });
                    }
                }
                _ => {
                    scanner.skip_value()?;
                }
            }

            scanner.skip_ws();
            match scanner.peek() {
                Some(b',') => scanner.pos += 1,
                Some(b'}') => break,
                _ => return None,
            }
        }
    }

    scanner.expect_byte(b'}')?;
    scanner.skip_ws();
    if scanner.pos != raw.len() || !seen_messages {
        return None;
    }
    Some(spans)
}

/// Extracts exact byte spans for top-level non-null `"state"` and `"questions"`
/// values from a Decisions JSON object.
///
/// Returns `None` if `raw` is not valid UTF-8, not a single JSON object, or
/// has duplicate `"state"` / `"questions"` keys. JSON `null` values are skipped.
pub fn extract_decision_spans(raw: &[u8]) -> Option<Vec<ByteSpan<DecisionSpanKind>>> {
    let text = std::str::from_utf8(raw).ok()?;
    let mut scanner = JsonScanner::new(raw, text);
    scanner.skip_ws();
    scanner.expect_byte(b'{')?;
    scanner.skip_ws();

    let mut spans = Vec::new();
    let mut seen_state = false;
    let mut seen_questions = false;

    if scanner.peek() != Some(b'}') {
        loop {
            scanner.skip_ws();
            let key = scanner.read_key()?;
            scanner.skip_ws();
            scanner.expect_byte(b':')?;
            scanner.skip_ws();

            match key.as_str() {
                "state" => {
                    if seen_state {
                        return None;
                    }
                    seen_state = true;
                    let (start, end) = scanner.skip_value()?;
                    if &raw[start..end] != b"null" {
                        spans.push(ByteSpan {
                            start,
                            end,
                            kind: DecisionSpanKind::State,
                        });
                    }
                }
                "questions" => {
                    if seen_questions {
                        return None;
                    }
                    seen_questions = true;
                    let (start, end) = scanner.skip_value()?;
                    if &raw[start..end] != b"null" {
                        spans.push(ByteSpan {
                            start,
                            end,
                            kind: DecisionSpanKind::Questions,
                        });
                    }
                }
                _ => {
                    scanner.skip_value()?;
                }
            }

            scanner.skip_ws();
            match scanner.peek() {
                Some(b',') => scanner.pos += 1,
                Some(b'}') => break,
                _ => return None,
            }
        }
    }

    scanner.expect_byte(b'}')?;
    scanner.skip_ws();
    if scanner.pos != raw.len() {
        return None;
    }
    Some(spans)
}

/// Zero-copy, iterative JSON scanner tracking exact UTF-8 byte offsets.
struct JsonScanner<'a> {
    bytes: &'a [u8],
    text: &'a str,
    pos: usize,
}

impl<'a> JsonScanner<'a> {
    fn new(bytes: &'a [u8], text: &'a str) -> Self {
        Self {
            bytes,
            text,
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_byte(&mut self, expected: u8) -> Option<()> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn skip_string(&mut self) -> Option<(usize, usize)> {
        let start = self.pos;
        self.expect_byte(b'"')?;
        while let Some(b) = self.peek() {
            match b {
                b'\\' => {
                    self.pos += 1;
                    if self.pos >= self.bytes.len() {
                        return None;
                    }
                    self.pos += 1;
                }
                b'"' => {
                    self.pos += 1;
                    return Some((start, self.pos));
                }
                0x00..=0x1F => return None,
                _ => self.pos += 1,
            }
        }
        None
    }

    fn read_key(&mut self) -> Option<String> {
        let (start, end) = self.skip_string()?;
        serde_json::from_str::<String>(&self.text[start..end]).ok()
    }

    fn skip_value(&mut self) -> Option<(usize, usize)> {
        self.skip_ws();
        let start = self.pos;
        match self.peek()? {
            b'"' => {
                self.skip_string()?;
            }
            b'{' | b'[' => {
                let mut depth = 0usize;
                while let Some(b) = self.peek() {
                    match b {
                        b'"' => {
                            self.skip_string()?;
                        }
                        b'{' | b'[' => {
                            depth += 1;
                            self.pos += 1;
                        }
                        b'}' | b']' => {
                            depth = depth.checked_sub(1)?;
                            self.pos += 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => self.pos += 1,
                    }
                }
                if depth != 0 {
                    return None;
                }
            }
            _ => {
                while let Some(b) = self.peek() {
                    if matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r') {
                        break;
                    }
                    self.pos += 1;
                }
                if self.pos == start {
                    return None;
                }
            }
        }
        Some((start, self.pos))
    }
}

#[cfg(test)]
#[path = "spans_tests.rs"]
mod tests;
