import zlib from 'node:zlib';
import type Database from 'better-sqlite3';

/** Blob/template codec tags (mirror of packages/rhd_ai_proxy/src/logging/blobs.rs). */
export const CODEC_RAW = 0;
export const CODEC_ZSTD = 1;

/** Request template framing tags (mirror of packages/rhd_ai_proxy/src/logging/spans.rs). */
export const TEMPLATE_TAG_RAW = 0x00;
export const TEMPLATE_TAG_SPANS = 0x01;

/** Batch size for `WHERE id IN (...)` blob lookups (safely below SQLite's parameter cap). */
const BLOB_LOOKUP_BATCH = 500;

/** Decompresses a stored blob/body according to its codec tag (`0 = raw`, `1 = zstd`). */
export function decompressBlob(codec: number, data: Uint8Array): Buffer {
  if (codec === CODEC_RAW) {
    return Buffer.from(data.buffer, data.byteOffset, data.byteLength);
  }
  if (codec === CODEC_ZSTD) {
    return zlib.zstdDecompressSync(data);
  }
  throw new Error(`unknown blob codec: ${codec}`);
}

/** Compresses `raw` with zstd when smaller than raw, matching `blobs::compress`. */
export function compressBlob(raw: Uint8Array): { codec: number; data: Buffer } {
  if (raw.length === 0) {
    return { codec: CODEC_RAW, data: Buffer.alloc(0) };
  }
  const compressed = zlib.zstdCompressSync(raw);
  if (compressed.length < raw.length) {
    return { codec: CODEC_ZSTD, data: compressed };
  }
  return { codec: CODEC_RAW, data: Buffer.from(raw) };
}

/** Encodes raw bytes with fallback tag `0x00` and optional zstd compression. */
export function encodeRawTemplate(raw: Uint8Array): { codec: number; template: Buffer } {
  const framed = Buffer.allocUnsafe(1 + raw.length);
  framed[0] = TEMPLATE_TAG_RAW;
  Buffer.from(raw.buffer, raw.byteOffset, raw.byteLength).copy(framed, 1);
  const { codec, data } = compressBlob(framed);
  return { codec, template: data };
}

/** Encodes literal segments interleaved with `blobs.id` references using tag `0x01`. */
export function encodeSpanTemplate(
  literals: Uint8Array[],
  blobIds: number[],
  tail: Uint8Array
): { codec: number; template: Buffer } {
  if (literals.length !== blobIds.length) {
    throw new Error('literals and blobIds must have the same length');
  }
  let totalLen = 1 + 4 + 4 + tail.length;
  for (const lit of literals) {
    totalLen += 4 + lit.length + 8;
  }
  const framed = Buffer.allocUnsafe(totalLen);
  let pos = 0;
  framed[pos++] = TEMPLATE_TAG_SPANS;
  framed.writeUInt32LE(blobIds.length, pos);
  pos += 4;
  for (let i = 0; i < blobIds.length; i++) {
    const lit = literals[i]!;
    framed.writeUInt32LE(lit.length, pos);
    pos += 4;
    Buffer.from(lit.buffer, lit.byteOffset, lit.byteLength).copy(framed, pos);
    pos += lit.length;
    framed.writeBigInt64LE(BigInt(blobIds[i]!), pos);
    pos += 8;
  }
  framed.writeUInt32LE(tail.length, pos);
  pos += 4;
  Buffer.from(tail.buffer, tail.byteOffset, tail.byteLength).copy(framed, pos);
  const { codec, data } = compressBlob(framed);
  return { codec, template: data };
}

interface BlobRow {
  id: number;
  codec: number;
  data: Uint8Array;
}

/** Batch-loads and decompresses unique blob ids from the `blobs` table. */
export function loadBlobsMap(db: Database.Database, ids: Iterable<number>): Map<number, Buffer> {
  const unique = [...new Set(ids)];
  const map = new Map<number, Buffer>();
  for (let offset = 0; offset < unique.length; offset += BLOB_LOOKUP_BATCH) {
    const batch = unique.slice(offset, offset + BLOB_LOOKUP_BATCH);
    const placeholders = batch.map(() => '?').join(',');
    const rows = db
      .prepare(`SELECT id, codec, data FROM blobs WHERE id IN (${placeholders})`)
      .all(...batch) as BlobRow[];
    for (const row of rows) {
      map.set(row.id, decompressBlob(row.codec, row.data));
    }
  }
  return map;
}

/**
 * Decodes a stored `(codec, template)` pair into the exact original request
 * bytes, resolving referenced `blobs.id` values from `db`.
 */
export function decodeTemplate(
  db: Database.Database,
  codec: number,
  template: Uint8Array
): Buffer {
  const framed = decompressBlob(codec, template);
  if (framed.length === 0) {
    throw new Error('empty request template');
  }
  const tag = framed[0]!;
  if (tag === TEMPLATE_TAG_RAW) {
    return framed.subarray(1);
  }
  if (tag !== TEMPLATE_TAG_SPANS) {
    throw new Error(`unknown template framing tag: 0x${tag.toString(16)}`);
  }

  let pos = 1;
  const ensure = (n: number) => {
    if (pos + n > framed.length) {
      throw new Error('truncated span template');
    }
  };
  ensure(4);
  const spanCount = framed.readUInt32LE(pos);
  pos += 4;

  const literals: Buffer[] = [];
  const blobIds: number[] = [];
  for (let i = 0; i < spanCount; i++) {
    ensure(4);
    const litLen = framed.readUInt32LE(pos);
    pos += 4;
    ensure(litLen + 8);
    literals.push(framed.subarray(pos, pos + litLen));
    pos += litLen;
    const blobId = Number(framed.readBigInt64LE(pos));
    pos += 8;
    blobIds.push(blobId);
  }
  ensure(4);
  const tailLen = framed.readUInt32LE(pos);
  pos += 4;
  ensure(tailLen);
  const tail = framed.subarray(pos, pos + tailLen);
  pos += tailLen;
  if (pos !== framed.length) {
    throw new Error('trailing bytes in span template');
  }

  const blobs = loadBlobsMap(db, blobIds);
  const parts: Buffer[] = [];
  for (let i = 0; i < spanCount; i++) {
    parts.push(literals[i]!);
    const blob = blobs.get(blobIds[i]!);
    if (blob === undefined) {
      throw new Error(`missing referenced blob id: ${blobIds[i]}`);
    }
    parts.push(blob);
  }
  parts.push(tail);
  return Buffer.concat(parts);
}
