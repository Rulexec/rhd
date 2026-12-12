//! Unit tests for [`crate::logging::spans`] — extracted to keep files under
//! the 400-line limit.

use std::path::Path;

use rusqlite::Connection;

use super::*;
use crate::logging::blobs::put_blob;
use crate::logging::schema::apply_schema;

fn memory_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    apply_schema(&conn, Path::new(":memory:")).unwrap();
    conn
}

#[test]
fn completions_round_trips_byte_exact_with_whitespace_unicode_and_tools_before_messages() {
    let conn = memory_db();
    let raw = r#"{
  "model": "glm-5.4",
  "tools": [
    {"type": "function", "function": {"name": "read", "description": "Read \"files\" — utf8 🚀"}}
  ],
  "messages": [
    {"role": "system", "content": "line1\nline2"},
    {"role": "user", "content": [{"type": "text", "text": "Привет! \"quotes\" \\ backslash"}]}
  ],
  "stream": true
}
"#
    .as_bytes();
    let spans = extract_completions_spans(raw).expect("valid completions JSON");
    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0].kind, CompletionsSpanKind::Tools);
    assert_eq!(spans[1].kind, CompletionsSpanKind::Message(0));
    assert_eq!(spans[2].kind, CompletionsSpanKind::Message(1));

    let resolved: Vec<(usize, usize, i64)> = spans
        .iter()
        .map(|sp| (sp.start, sp.end, put_blob(&conn, &raw[sp.start..sp.end]).unwrap()))
        .collect();
    let (codec, template) = encode_span_template(raw, &resolved);
    let rebuilt = decode_template(&conn, codec, &template).unwrap();
    assert_eq!(rebuilt, raw);
}

#[test]
fn completions_deduplicates_shared_messages_and_tools_across_turns() {
    let conn = memory_db();
    let turn1 = br#"{"model":"m","tools":[{"type":"function","function":{"name":"a"}}],"messages":[{"role":"system","content":"sys"},{"role":"user","content":"u1"}]}"#;
    let turn2 = br#"{"model":"m","tools":[{"type":"function","function":{"name":"a"}}],"messages":[{"role":"system","content":"sys"},{"role":"user","content":"u1"},{"role":"assistant","content":"a1"}]}"#;

    for raw in [turn1.as_slice(), turn2.as_slice()] {
        let spans = extract_completions_spans(raw).unwrap();
        let resolved: Vec<(usize, usize, i64)> = spans
            .iter()
            .map(|sp| (sp.start, sp.end, put_blob(&conn, &raw[sp.start..sp.end]).unwrap()))
            .collect();
        let (codec, template) = encode_span_template(raw, &resolved);
        assert_eq!(decode_template(&conn, codec, &template).unwrap(), raw);
    }

    // 1 tools + 3 unique messages = 4 blobs total (not 3 + 4 = 7).
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM blobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 4);
}

#[test]
fn completions_handles_escaped_keys_and_rejects_duplicates_or_invalid() {
    let escaped = br#"{"mess\u0061ges":[{"role":"user","content":"ok"}]}"#;
    let spans = extract_completions_spans(escaped).unwrap();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].kind, CompletionsSpanKind::Message(0));

    // Duplicate messages key falls back cleanly (returns None).
    let dup = br#"{"messages":[{"role":"user","content":"a"}],"messages":[{"role":"user","content":"b"}]}"#;
    assert!(extract_completions_spans(dup).is_none());

    // Non-object / truncated / invalid UTF-8 return None.
    assert!(extract_completions_spans(b"[1,2]").is_none());
    assert!(extract_completions_spans(b"{\"messages\":[{\"a\":1}").is_none());
    assert!(extract_completions_spans(&[0x7b, 0xff, 0x7d]).is_none());
}

#[test]
fn decisions_extracts_state_and_questions_and_skips_null() {
    let conn = memory_db();
    let raw = br#"{"model":"any","state":"charged twice","questions":{"q1":{"type":"noul"}}}"#;
    let spans = extract_decision_spans(raw).unwrap();
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].kind, DecisionSpanKind::State);
    assert_eq!(spans[1].kind, DecisionSpanKind::Questions);
    assert_eq!(&raw[spans[0].start..spans[0].end], br#""charged twice""#);
    assert_eq!(
        &raw[spans[1].start..spans[1].end],
        br#"{"q1":{"type":"noul"}}"#
    );

    let resolved: Vec<(usize, usize, i64)> = spans
        .iter()
        .map(|sp| (sp.start, sp.end, put_blob(&conn, &raw[sp.start..sp.end]).unwrap()))
        .collect();
    let (codec, template) = encode_span_template(raw, &resolved);
    assert_eq!(decode_template(&conn, codec, &template).unwrap(), raw);

    // Null state/questions produce no spans and still round-trip via raw fallback.
    let with_nulls = br#"{"model":"any","state":null,"questions":null}"#;
    let spans = extract_decision_spans(with_nulls).unwrap();
    assert!(spans.is_empty());
    let (codec, template) = encode_span_template(with_nulls, &[]);
    assert_eq!(decode_template(&conn, codec, &template).unwrap(), with_nulls);
}

#[test]
fn raw_fallback_preserves_arbitrary_non_utf8_bytes() {
    let conn = memory_db();
    let raw = [0x00, 0xff, 0xfe, b'h', b'i', 0x80];
    let (codec, template) = encode_raw_fallback(&raw);
    assert_eq!(decode_template(&conn, codec, &template).unwrap(), raw);
}
