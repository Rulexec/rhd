//! Content-addressed blob storage with optional zstd compression.
//!
//! Shared across completions raw request spans (`messages[i]`, `tools`),
//! normalized `messages` rows, assembled responses, and Decisions `state` /
//! `questions` spans. Every blob is keyed by the 32-byte `blake3` digest of
//! its **uncompressed** bytes and stored with `CODEC_ZSTD` only when
//! compression actually shrinks it (`compressed.len() < raw.len()`).

use std::collections::HashMap;
use std::io::Cursor;

use rusqlite::{params, Connection, OptionalExtension};

use crate::logging::db::LoggingError;

/// Uncompressed raw bytes.
pub const CODEC_RAW: i64 = 0;
/// Standard zstd frame.
pub const CODEC_ZSTD: i64 = 1;

/// Default zstd compression level (fast write path, strong ratio on JSON/SSE).
const ZSTD_LEVEL: i32 = 3;

/// Compresses `raw` with zstd when doing so shrinks the payload; otherwise
/// returns the original bytes tagged with [`CODEC_RAW`].
pub fn compress(raw: &[u8]) -> (i64, Vec<u8>) {
    if raw.is_empty() {
        return (CODEC_RAW, Vec::new());
    }
    match zstd::bulk::compress(raw, ZSTD_LEVEL) {
        Ok(compressed) if compressed.len() < raw.len() => (CODEC_ZSTD, compressed),
        _ => (CODEC_RAW, raw.to_vec()),
    }
}

/// Decompresses `data` according to `codec` (`CODEC_RAW` or `CODEC_ZSTD`).
pub fn decompress(codec: i64, data: &[u8]) -> Result<Vec<u8>, LoggingError> {
    match codec {
        CODEC_RAW => Ok(data.to_vec()),
        CODEC_ZSTD => zstd::stream::decode_all(Cursor::new(data))
            .map_err(|err| LoggingError::Codec(format!("zstd decompression failed: {err}"))),
        other => Err(LoggingError::Codec(format!("unknown blob codec: {other}"))),
    }
}

/// Inserts `raw` into `blobs` (deduplicating by `blake3(raw)`) and returns its
/// row id. Safe under concurrent writers via `INSERT OR IGNORE`.
pub fn put_blob(conn: &Connection, raw: &[u8]) -> Result<i64, LoggingError> {
    let hash = blake3::hash(raw);
    let hash_bytes = hash.as_bytes().as_slice();
    {
        let mut select = conn.prepare_cached("SELECT id FROM blobs WHERE hash = ?1")?;
        if let Some(id) = select
            .query_row(params![hash_bytes], |row| row.get::<_, i64>(0))
            .optional()?
        {
            return Ok(id);
        }
    }
    let (codec, data) = compress(raw);
    let inserted = {
        let mut insert = conn.prepare_cached(
            "INSERT OR IGNORE INTO blobs (hash, codec, data) VALUES (?1, ?2, ?3)",
        )?;
        insert.execute(params![hash_bytes, codec, data])?
    };
    if inserted == 1 {
        return Ok(conn.last_insert_rowid());
    }
    let mut select = conn.prepare_cached("SELECT id FROM blobs WHERE hash = ?1")?;
    let id: i64 = select.query_row(params![hash_bytes], |row| row.get(0))?;
    Ok(id)
}

/// Like [`put_blob`], backed by an in-memory `blake3 -> id` cache for bulk
/// migration so repeated blobs avoid SQLite lookups completely.
pub fn put_blob_cached(
    conn: &Connection,
    raw: &[u8],
    cache: &mut HashMap<[u8; 32], i64>,
) -> Result<i64, LoggingError> {
    let hash = *blake3::hash(raw).as_bytes();
    if let Some(&id) = cache.get(&hash) {
        return Ok(id);
    }
    let (codec, data) = compress(raw);
    let inserted = {
        let mut insert = conn.prepare_cached(
            "INSERT OR IGNORE INTO blobs (hash, codec, data) VALUES (?1, ?2, ?3)",
        )?;
        insert.execute(params![hash.as_slice(), codec, data])?
    };
    let id = if inserted == 1 {
        conn.last_insert_rowid()
    } else {
        let mut select = conn.prepare_cached("SELECT id FROM blobs WHERE hash = ?1")?;
        select.query_row(params![hash.as_slice()], |row| row.get(0))?
    };
    cache.insert(hash, id);
    Ok(id)
}

/// Reads and decompresses one blob by row id.
pub fn get_blob(conn: &Connection, blob_id: i64) -> Result<Vec<u8>, LoggingError> {
    let mut select = conn.prepare_cached("SELECT codec, data FROM blobs WHERE id = ?1")?;
    let (codec, data): (i64, Vec<u8>) =
        select.query_row(params![blob_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    decompress(codec, &data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::schema::apply_schema;
    use std::path::Path;

    fn memory_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        apply_schema(&conn, Path::new(":memory:")).unwrap();
        conn
    }

    #[test]
    fn compress_uses_zstd_when_smaller_and_raw_when_not() {
        // Tiny/incompressible input stays raw.
        let (codec, data) = compress(b"hi");
        assert_eq!(codec, CODEC_RAW);
        assert_eq!(data, b"hi");
        assert_eq!(decompress(codec, &data).unwrap(), b"hi");

        // Empty input stays raw.
        let (codec, data) = compress(b"");
        assert_eq!(codec, CODEC_RAW);
        assert!(data.is_empty());

        // Repetitive JSON compresses with zstd and round-trips identically.
        let repeated = r#"{"role":"assistant","content":"hello world "}"#.repeat(50);
        let (codec, data) = compress(repeated.as_bytes());
        assert_eq!(codec, CODEC_ZSTD);
        assert!(data.len() < repeated.len());
        assert_eq!(decompress(codec, &data).unwrap(), repeated.as_bytes());
    }

    #[test]
    fn decompress_rejects_unknown_codec() {
        let err = decompress(99, b"abc").unwrap_err();
        assert!(err.to_string().contains("unknown blob codec: 99"));
    }

    #[test]
    fn put_blob_deduplicates_by_content_hash() {
        let conn = memory_db();
        let payload = br#"{"role":"user","content":"same message repeated"}"#;
        let first = put_blob(&conn, payload).unwrap();
        let second = put_blob(&conn, payload).unwrap();
        assert_eq!(first, second);
        assert_eq!(get_blob(&conn, first).unwrap(), payload);

        let other = put_blob(&conn, br#"{"role":"user","content":"different"}"#).unwrap();
        assert_ne!(first, other);
    }

    #[test]
    fn put_blob_cached_reuses_ids_across_calls() {
        let conn = memory_db();
        let mut cache = HashMap::new();
        let payload = b"repeated payload ".repeat(20);
        let a = put_blob_cached(&conn, &payload, &mut cache).unwrap();
        let b = put_blob_cached(&conn, &payload, &mut cache).unwrap();
        assert_eq!(a, b);
        assert_eq!(cache.len(), 1);
        assert_eq!(get_blob(&conn, a).unwrap(), payload);
    }
}
