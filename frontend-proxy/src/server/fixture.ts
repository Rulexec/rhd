import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import Database from 'better-sqlite3';
import { compressBlob, encodeRawTemplate } from './codec.js';
import { DB_FILE_NAME, EXPECTED_LOGGING_SCHEMA_VERSION } from './db.js';

// COPIED from packages/rhd_ai_proxy/src/logging/schema.rs (SCHEMA, v5). Keep in sync.
// The viewer must not depend on the Rust crate, so the DDL is deliberately
// duplicated here. (The DDL sits in a template literal: keep the SQL comments
// free of backticks.)
export const LOGGING_SCHEMA = `
CREATE TABLE IF NOT EXISTS blobs (
    id    INTEGER PRIMARY KEY,
    hash  BLOB UNIQUE NOT NULL,
    codec INTEGER NOT NULL,
    data  BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS chats (
    id         INTEGER PRIMARY KEY,
    title      TEXT NOT NULL,
    model      TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS prefix_hashes (
    hash    BLOB PRIMARY KEY,
    chat_id INTEGER NOT NULL REFERENCES chats(id),
    len     INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_prefix_hashes_chat ON prefix_hashes(chat_id, len);
CREATE TABLE IF NOT EXISTS requests (
    id                         INTEGER PRIMARY KEY,
    chat_id                    INTEGER NOT NULL REFERENCES chats(id),
    ts                         TEXT NOT NULL,
    method                     TEXT NOT NULL,
    path                       TEXT NOT NULL,
    model                      TEXT,
    stream                     INTEGER NOT NULL DEFAULT 0,
    status                     INTEGER,
    duration_ms                INTEGER,
    error                      TEXT,
    response_assembled_blob_id INTEGER REFERENCES blobs(id),
    response_model             TEXT,
    usage                      TEXT,
    response_meta              TEXT
);
CREATE INDEX IF NOT EXISTS idx_requests_chat ON requests(chat_id, id);
CREATE TABLE IF NOT EXISTS raw (
    request_id       INTEGER PRIMARY KEY REFERENCES requests(id),
    request_codec    INTEGER NOT NULL,
    request_template BLOB NOT NULL,
    response_codec   INTEGER,
    response_body    BLOB,
    response_pruned  INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_raw_active_response
    ON raw(request_id) WHERE response_body IS NOT NULL;
CREATE TABLE IF NOT EXISTS messages (
    id             INTEGER PRIMARY KEY,
    chat_id        INTEGER NOT NULL REFERENCES chats(id),
    seq            INTEGER NOT NULL,
    role           TEXT NOT NULL,
    canonical_hash BLOB NOT NULL,
    blob_id        INTEGER NOT NULL REFERENCES blobs(id),
    tool_call_id   TEXT,
    name           TEXT,
    source         TEXT NOT NULL CHECK (source IN ('history', 'response')),
    request_id     INTEGER NOT NULL REFERENCES requests(id),
    UNIQUE (chat_id, seq)
);
CREATE TABLE IF NOT EXISTS decision_requests (
    id                INTEGER PRIMARY KEY,
    ts                TEXT NOT NULL,
    path              TEXT NOT NULL,
    model             TEXT,
    status            INTEGER,
    duration_ms       INTEGER,
    error             TEXT,
    provider          TEXT,
    attempts          INTEGER,
    state_blob_id     INTEGER REFERENCES blobs(id),
    questions_blob_id INTEGER REFERENCES blobs(id),
    answers           TEXT,
    response_model    TEXT,
    usage             TEXT
);
CREATE TABLE IF NOT EXISTS decision_raw (
    decision_id      INTEGER PRIMARY KEY REFERENCES decision_requests(id),
    request_codec    INTEGER NOT NULL,
    request_template BLOB NOT NULL,
    response_codec   INTEGER,
    response_body    BLOB
);
`;

export interface FixtureDb {
  db: Database.Database;
  /** The directory containing chats.sqlite3 (use as VITE_PROXY_LOGS_PATH). */
  dir: string;
  cleanup: () => void;
}

export function createFixtureDb(): FixtureDb {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'frontend-proxy-logs-'));
  const db = new Database(path.join(dir, DB_FILE_NAME));
  db.pragma('auto_vacuum = INCREMENTAL');
  db.exec(LOGGING_SCHEMA);
  db.pragma(`user_version = ${EXPECTED_LOGGING_SCHEMA_VERSION}`);
  return {
    db,
    dir,
    cleanup: () => {
      db.close();
      fs.rmSync(dir, { recursive: true, force: true });
    }
  };
}

/**
 * Inserts a content-addressed blob in fixture tests (uses SHA-256 as the 32-byte
 * unique key — the viewer only reads blobs by `id`, never by hash).
 */
export function putFixtureBlob(db: Database.Database, raw: Uint8Array | string): number {
  const bytes = typeof raw === 'string' ? Buffer.from(raw, 'utf-8') : Buffer.from(raw);
  const hash = crypto.createHash('sha256').update(bytes).digest();
  const existing = db.prepare('SELECT id FROM blobs WHERE hash = ?').get(hash) as
    | { id: number }
    | undefined;
  if (existing) {
    return existing.id;
  }
  const { codec, data } = compressBlob(bytes);
  const info = db
    .prepare('INSERT INTO blobs (hash, codec, data) VALUES (?, ?, ?)')
    .run(hash, codec, data);
  return Number(info.lastInsertRowid);
}

export interface SeedRequest {
  chatId: number;
  ts?: string;
  model?: string | null;
  stream?: boolean;
  status?: number | null;
  durationMs?: number | null;
  error?: string | null;
  responseAssembled?: string | null;
  responseModel?: string | null;
  usage?: unknown;
  responseMeta?: unknown;
  requestBody: string;
  responseBody?: string | null;
  responseBodyPruned?: boolean;
}

/** Insert one chat; returns its id. */
export function seedChat(db: Database.Database, title: string, model: string | null = null): number {
  const now = new Date().toISOString();
  const info = db
    .prepare('INSERT INTO chats (title, model, created_at, updated_at) VALUES (?, ?, ?, ?)')
    .run(title, model, now, now);
  return Number(info.lastInsertRowid);
}

/** Insert one request + raw row (v5); returns the request id. */
export function seedRequest(db: Database.Database, seed: SeedRequest): number {
  const jsonText = (value: unknown): string | null =>
    value === undefined || value === null ? null : JSON.stringify(value);
  const assembledBlobId =
    seed.responseAssembled === undefined || seed.responseAssembled === null
      ? null
      : putFixtureBlob(db, seed.responseAssembled);
  const info = db
    .prepare(
      `INSERT INTO requests (chat_id, ts, method, path, model, stream, status, duration_ms, error,
                             response_assembled_blob_id, response_model, usage, response_meta)
       VALUES (?, ?, 'POST', '/v1/chat/completions', ?, ?, ?, ?, ?, ?, ?, ?, ?)`
    )
    .run(
      seed.chatId,
      seed.ts ?? new Date().toISOString(),
      seed.model ?? null,
      seed.stream ? 1 : 0,
      seed.status ?? null,
      seed.durationMs ?? null,
      seed.error ?? null,
      assembledBlobId,
      seed.responseModel ?? null,
      jsonText(seed.usage),
      jsonText(seed.responseMeta)
    );
  const requestId = Number(info.lastInsertRowid);
  const reqEncoded = encodeRawTemplate(Buffer.from(seed.requestBody, 'utf-8'));
  const respEncoded =
    seed.responseBody === undefined || seed.responseBody === null
      ? null
      : compressBlob(Buffer.from(seed.responseBody, 'utf-8'));
  db.prepare(
    `INSERT INTO raw (request_id, request_codec, request_template, response_codec, response_body, response_pruned)
     VALUES (?, ?, ?, ?, ?, ?)`
  ).run(
    requestId,
    reqEncoded.codec,
    reqEncoded.template,
    respEncoded?.codec ?? null,
    respEncoded?.data ?? null,
    seed.responseBodyPruned ? 1 : 0
  );
  return requestId;
}

/** One seeded decisions request (schema v5). */
export interface SeedDecision {
  ts?: string;
  path?: string;
  model?: string | null;
  status?: number | null;
  durationMs?: number | null;
  error?: string | null;
  provider?: string | null;
  attempts?: number | null;
  state?: unknown;
  questions?: unknown;
  answers?: unknown;
  responseModel?: string | null;
  usage?: unknown;
  requestBody: string;
  responseBody?: string | null;
}

/** Insert one decisions request row + decision_raw row; returns the row id. */
export function seedDecision(db: Database.Database, seed: SeedDecision): number {
  const jsonText = (value: unknown): string | null =>
    value === undefined || value === null ? null : JSON.stringify(value);
  const stateBlobId =
    seed.state === undefined || seed.state === null
      ? null
      : putFixtureBlob(db, JSON.stringify(seed.state));
  const questionsBlobId =
    seed.questions === undefined || seed.questions === null
      ? null
      : putFixtureBlob(db, JSON.stringify(seed.questions));
  const info = db
    .prepare(
      `INSERT INTO decision_requests
        (ts, path, model, status, duration_ms, error, provider, attempts,
         state_blob_id, questions_blob_id, answers, response_model, usage)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`
    )
    .run(
      seed.ts ?? new Date().toISOString(),
      seed.path ?? '/decisions',
      seed.model ?? null,
      seed.status ?? null,
      seed.durationMs ?? null,
      seed.error ?? null,
      seed.provider ?? null,
      seed.attempts ?? null,
      stateBlobId,
      questionsBlobId,
      jsonText(seed.answers),
      seed.responseModel ?? null,
      jsonText(seed.usage)
    );
  const decisionId = Number(info.lastInsertRowid);
  const reqEncoded = encodeRawTemplate(Buffer.from(seed.requestBody, 'utf-8'));
  const respEncoded =
    seed.responseBody === undefined || seed.responseBody === null
      ? null
      : compressBlob(Buffer.from(seed.responseBody, 'utf-8'));
  db.prepare(
    `INSERT INTO decision_raw (decision_id, request_codec, request_template, response_codec, response_body)
     VALUES (?, ?, ?, ?, ?)`
  ).run(
    decisionId,
    reqEncoded.codec,
    reqEncoded.template,
    respEncoded?.codec ?? null,
    respEncoded?.data ?? null
  );
  return decisionId;
}

/** One seeded message row: the full message object plus row metadata. */
export interface SeedMessage {
  message: Record<string, unknown>;
  source?: 'history' | 'response';
}

/** Insert message rows for a chat (v5: payload stored in `blobs`). */
export function seedMessages(
  db: Database.Database,
  chatId: number,
  requestId: number,
  seeds: SeedMessage[]
): void {
  const insert = db.prepare(
    `INSERT INTO messages
       (chat_id, seq, role, canonical_hash, blob_id, tool_call_id, name, source, request_id)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`
  );
  let seq =
    (
      db
        .prepare('SELECT COALESCE(MAX(seq), -1) AS max FROM messages WHERE chat_id = ?')
        .get(chatId) as { max: number }
    ).max + 1;
  for (const seed of seeds) {
    const message = seed.message;
    const role = typeof message.role === 'string' ? message.role : 'unknown';
    const json = JSON.stringify(message);
    const hash = crypto.createHash('sha256').update(json).digest();
    const blobId = putFixtureBlob(db, json);
    insert.run(
      chatId,
      seq,
      role,
      hash,
      blobId,
      typeof message.tool_call_id === 'string' ? message.tool_call_id : null,
      typeof message.name === 'string' ? message.name : null,
      seed.source ?? 'history',
      requestId
    );
    seq += 1;
  }
}
