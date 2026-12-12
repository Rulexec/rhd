//! Binary template framing for byte-exact raw request bodies.
//!
//! Format (before optional zstd compression via [`crate::logging::blobs::compress`]):
//! - Tag `0x00` (raw fallback): `[0x00][raw_bytes...]`
//! - Tag `0x01` (span template): `[0x01][u32_le span_count]` followed by
//!   `span_count` entries of `[u32_le lit_len][lit_bytes][i64_le blob_id]`,
//!   ending with `[u32_le tail_len][tail_bytes]`.

use rusqlite::Connection;

use crate::logging::blobs::{compress, decompress, get_blob};
use crate::logging::db::LoggingError;

/// Framing tag: remaining bytes are the verbatim raw request body.
pub const TEMPLATE_TAG_RAW: u8 = 0x00;
/// Framing tag: literal byte segments interleaved with `blobs.id` references.
pub const TEMPLATE_TAG_SPANS: u8 = 0x01;

/// Encodes `raw` using the verbatim raw fallback framing (`TEMPLATE_TAG_RAW`)
/// and compresses it via [`compress`].
pub fn encode_raw_fallback(raw: &[u8]) -> (i64, Vec<u8>) {
    let mut framed = Vec::with_capacity(1 + raw.len());
    framed.push(TEMPLATE_TAG_RAW);
    framed.extend_from_slice(raw);
    compress(&framed)
}

/// Encodes `raw` with its resolved `(start, end, blob_id)` spans (must be in
/// strictly ascending, non-overlapping order) into the binary span framing
/// (`TEMPLATE_TAG_SPANS`) and compresses it via [`compress`].
///
/// Falls back to [`encode_raw_fallback`] when `spans` is empty or any length
/// exceeds `u32::MAX`.
pub fn encode_span_template(raw: &[u8], spans: &[(usize, usize, i64)]) -> (i64, Vec<u8>) {
    if spans.is_empty() {
        return encode_raw_fallback(raw);
    }
    let Ok(count) = u32::try_from(spans.len()) else {
        return encode_raw_fallback(raw);
    };

    let mut framed = Vec::with_capacity(1 + 4 + spans.len() * 16 + 64);
    framed.push(TEMPLATE_TAG_SPANS);
    framed.extend_from_slice(&count.to_le_bytes());

    let mut cursor = 0usize;
    for &(start, end, blob_id) in spans {
        if start < cursor || end < start || end > raw.len() {
            return encode_raw_fallback(raw);
        }
        let lit = &raw[cursor..start];
        let Ok(lit_len) = u32::try_from(lit.len()) else {
            return encode_raw_fallback(raw);
        };
        framed.extend_from_slice(&lit_len.to_le_bytes());
        framed.extend_from_slice(lit);
        framed.extend_from_slice(&blob_id.to_le_bytes());
        cursor = end;
    }

    let tail = &raw[cursor..];
    let Ok(tail_len) = u32::try_from(tail.len()) else {
        return encode_raw_fallback(raw);
    };
    framed.extend_from_slice(&tail_len.to_le_bytes());
    framed.extend_from_slice(tail);
    compress(&framed)
}

/// Decodes a stored `(codec, template)` pair back into the exact original
/// request bytes, resolving any referenced `blobs.id` values from `conn`.
pub fn decode_template(
    conn: &Connection,
    codec: i64,
    template: &[u8],
) -> Result<Vec<u8>, LoggingError> {
    let framed = decompress(codec, template)?;
    let Some(&tag) = framed.first() else {
        return Err(LoggingError::Codec("empty request template".to_string()));
    };
    match tag {
        TEMPLATE_TAG_RAW => Ok(framed[1..].to_vec()),
        TEMPLATE_TAG_SPANS => decode_spans_body(conn, &framed[1..]),
        other => Err(LoggingError::Codec(format!(
            "unknown template framing tag: {other:#x}"
        ))),
    }
}

fn decode_spans_body(conn: &Connection, body: &[u8]) -> Result<Vec<u8>, LoggingError> {
    let mut pos = 0usize;
    let count = read_u32(body, &mut pos)? as usize;
    let mut out = Vec::new();
    for _ in 0..count {
        let lit_len = read_u32(body, &mut pos)? as usize;
        let lit = read_slice(body, &mut pos, lit_len)?;
        out.extend_from_slice(lit);
        let blob_id = read_i64(body, &mut pos)?;
        let blob = get_blob(conn, blob_id)?;
        out.extend_from_slice(&blob);
    }
    let tail_len = read_u32(body, &mut pos)? as usize;
    let tail = read_slice(body, &mut pos, tail_len)?;
    out.extend_from_slice(tail);
    if pos != body.len() {
        return Err(LoggingError::Codec(
            "trailing bytes in span template".to_string(),
        ));
    }
    Ok(out)
}

fn read_u32(buf: &[u8], pos: &mut usize) -> Result<u32, LoggingError> {
    let bytes = read_slice(buf, pos, 4)?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

fn read_i64(buf: &[u8], pos: &mut usize) -> Result<i64, LoggingError> {
    let bytes = read_slice(buf, pos, 8)?;
    Ok(i64::from_le_bytes(bytes.try_into().unwrap()))
}

fn read_slice<'a>(buf: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], LoggingError> {
    let end = pos
        .checked_add(len)
        .ok_or_else(|| LoggingError::Codec("template length overflow".to_string()))?;
    if end > buf.len() {
        return Err(LoggingError::Codec("truncated span template".to_string()));
    }
    let slice = &buf[*pos..end];
    *pos = end;
    Ok(slice)
}
