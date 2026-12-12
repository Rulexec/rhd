import type Database from 'better-sqlite3';
import type {
  ChatDetail,
  ChatSummary,
  ConversationTurn,
  DecisionDetail,
  DecisionSummary,
  DecisionsPage,
  DecisionsResponse,
  RequestDetail,
  RequestSummary
} from '../lib/api/schemas.js';
import { decodeTemplate, decompressBlob, loadBlobsMap } from './codec.js';

/**
 * All SQL lives here. READ-ONLY BY CONSTRUCTION: every statement is a SELECT —
 * this module is the enforcement point of the viewer's read-only guarantee.
 */

interface ChatRow {
  id: number;
  title: string;
  model: string | null;
  created_at: string;
  updated_at: string;
  request_count: number;
}

interface RequestRow {
  id: number;
  chat_id: number;
  ts: string;
  method: string;
  path: string;
  model: string | null;
  stream: number;
  status: number | null;
  duration_ms: number | null;
  error: string | null;
  has_assembled: number;
  response_model: string | null;
  usage: string | null;
}

interface RequestDetailRow extends RequestRow {
  response_assembled_blob_id: number | null;
  response_meta: string | null;
  request_codec: number;
  request_template: Uint8Array;
  response_codec: number | null;
  response_body: Uint8Array | null;
  response_pruned: number;
}

/** One `decision_requests` row (schema v5: state/questions reference `blobs`). */
interface DecisionRow {
  id: number;
  ts: string;
  path: string;
  model: string | null;
  status: number | null;
  duration_ms: number | null;
  error: string | null;
  provider: string | null;
  attempts: number | null;
  state_blob_id: number | null;
  questions_blob_id: number | null;
  answers: string | null;
  response_model: string | null;
  usage: string | null;
}

interface DecisionDetailRow extends DecisionRow {
  request_codec: number;
  request_template: Uint8Array;
  response_codec: number | null;
  response_body: Uint8Array | null;
}

const DECISION_SUMMARY_COLUMNS = `
  id, ts, path, model, status, duration_ms, error, provider, attempts,
  state_blob_id, questions_blob_id, answers, response_model, usage
`;

function toChatSummary(row: ChatRow): ChatSummary {
  return {
    id: row.id,
    title: row.title,
    model: row.model,
    createdAt: row.created_at,
    updatedAt: row.updated_at,
    requestCount: row.request_count
  };
}

function toRequestSummary(row: RequestRow): RequestSummary {
  return {
    id: row.id,
    chatId: row.chat_id,
    ts: row.ts,
    method: row.method,
    path: row.path,
    model: row.model,
    stream: row.stream === 1,
    status: row.status,
    durationMs: row.duration_ms,
    error: row.error,
    hasAssembled: row.has_assembled === 1,
    ...toReplyMeta(row)
  };
}

function decodeOptionalBody(codec: number | null, data: Uint8Array | null): string | null {
  if (codec === null || data === null) {
    return null;
  }
  return decompressBlob(codec, data).toString('utf-8');
}

function toDecisionSummary(
  row: DecisionRow,
  parsedBlobs: Map<number, unknown>
): DecisionSummary {
  return {
    id: row.id,
    ts: row.ts,
    path: row.path,
    model: row.model,
    status: row.status,
    durationMs: row.duration_ms,
    error: row.error,
    provider: row.provider,
    attempts: row.attempts,
    state: row.state_blob_id === null ? null : (parsedBlobs.get(row.state_blob_id) ?? null),
    questions:
      row.questions_blob_id === null ? null : (parsedBlobs.get(row.questions_blob_id) ?? null),
    answers: parseJsonText(row.answers),
    ...toReplyMeta(row)
  };
}

/** A non-array object. */
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/**
 * What the reply said about itself: the model it names, its `usage` parsed
 * back into a value, and `usage.cost` as a plain number — never estimated.
 */
function toReplyMeta(row: { response_model: string | null; usage: string | null }) {
  const usage = parseJsonText(row.usage);
  const cost = isRecord(usage) && typeof usage.cost === 'number' ? usage.cost : null;
  return { responseModel: row.response_model, usage, cost };
}

/**
 * Parse a stored JSON-text column back into a value. On parse failure the raw
 * text passes through unchanged so a corrupt row cannot take the API down.
 */
function parseJsonText(text: string | null): unknown {
  if (text === null) {
    return null;
  }
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return text;
  }
}

/** Batch-loads `blobs` by id and parses each unique UTF-8 JSON blob once. */
function loadParsedBlobs(db: Database.Database, ids: (number | null)[]): Map<number, unknown> {
  const nonNull = ids.filter((id): id is number => id !== null);
  const rawBlobs = loadBlobsMap(db, nonNull);
  const parsed = new Map<number, unknown>();
  for (const [id, buf] of rawBlobs) {
    parsed.set(id, parseJsonText(buf.toString('utf-8')));
  }
  return parsed;
}

interface MessageRow {
  seq: number;
  role: string;
  tool_call_id: string | null;
  name: string | null;
  source: string;
  request_id: number;
  codec: number;
  data: Uint8Array;
}

/** Chat summaries with request counts, most recently active first. */
export function listChats(db: Database.Database): ChatSummary[] {
  const stmt = db.prepare(`
    SELECT c.id, c.title, c.model, c.created_at, c.updated_at,
           (SELECT COUNT(*) FROM requests r WHERE r.chat_id = c.id) AS request_count
    FROM chats c
    ORDER BY c.updated_at DESC, c.id DESC
  `);
  return stmt.all().map((row) => toChatSummary(row as ChatRow));
}

/** Request summaries of one chat, oldest first. Returns null when the chat does not exist. */
export function listRequests(db: Database.Database, chatId: number): RequestSummary[] | null {
  const chat = db
    .prepare('SELECT id FROM chats WHERE id = ?')
    .get(chatId) as { id: number } | undefined;
  if (!chat) {
    return null;
  }
  const stmt = db.prepare(`
    SELECT id, chat_id, ts, method, path, model, stream, status, duration_ms, error,
           response_assembled_blob_id IS NOT NULL AS has_assembled, response_model, usage
    FROM requests
    WHERE chat_id = ?
    ORDER BY id ASC
  `);
  return stmt.all(chatId).map((row) => toRequestSummary(row as RequestRow));
}

/**
 * Conversation view of a chat: normalized `messages` rows joined with `blobs`
 * in seq order, followed by a pending/error tail for the latest request.
 */
export function buildConversation(
  db: Database.Database,
  chatId: number
): ConversationTurn[] {
  const rows = db.prepare(`
    SELECT m.seq, m.role, m.tool_call_id, m.name, m.source, m.request_id,
           b.codec, b.data
    FROM messages m
    JOIN blobs b ON b.id = m.blob_id
    WHERE m.chat_id = ?
    ORDER BY m.seq ASC
  `).all(chatId) as MessageRow[];

  const turns: ConversationTurn[] = rows.map((row) => {
    const text = decompressBlob(row.codec, row.data).toString('utf-8');
    const parsed = parseJsonText(text);
    let content: unknown;
    let toolCalls: unknown[] | null = null;
    if (isRecord(parsed)) {
      content = parsed.content === undefined || parsed.content === null ? null : parsed.content;
      if (Array.isArray(parsed.tool_calls) && parsed.tool_calls.length > 0) {
        toolCalls = parsed.tool_calls;
      }
    } else {
      content = parsed;
    }
    return {
      kind: 'message' as const,
      seq: row.seq,
      role: row.role,
      source: row.source === 'response' ? ('response' as const) : ('history' as const),
      content,
      toolCalls,
      toolCallId: row.tool_call_id,
      name: row.name,
      requestId: row.request_id
    };
  });

  const latest = db.prepare(`
    SELECT id, status, error FROM requests
    WHERE chat_id = ?
    ORDER BY id DESC
    LIMIT 1
  `).get(chatId) as
    | { id: number; status: number | null; error: string | null }
    | undefined;

  if (latest && latest.status === null && latest.error === null) {
    turns.push({ kind: 'pending', requestId: latest.id });
  } else if (latest && latest.error !== null) {
    turns.push({ kind: 'error', requestId: latest.id, error: latest.error });
  }

  return turns;
}

/** Full chat detail (summary + requests + conversation). Null when the chat does not exist. */
export function getChatDetail(db: Database.Database, chatId: number): ChatDetail | null {
  const requests = listRequests(db, chatId);
  if (requests === null) {
    return null;
  }
  const summaryRow = db.prepare(`
    SELECT c.id, c.title, c.model, c.created_at, c.updated_at,
           (SELECT COUNT(*) FROM requests r WHERE r.chat_id = c.id) AS request_count
    FROM chats c
    WHERE c.id = ?
  `).get(chatId) as ChatRow | undefined;
  return {
    chat: toChatSummary(summaryRow!),
    requests,
    conversation: buildConversation(db, chatId)
  };
}

/** Full request detail incl. byte-exact reconstructed raw request and decompressed response. */
export function getRequestDetail(db: Database.Database, requestId: number): RequestDetail | null {
  const row = db.prepare(`
    SELECT r.id, r.chat_id, r.ts, r.method, r.path, r.model, r.stream, r.status,
           r.duration_ms, r.error, r.response_assembled_blob_id IS NOT NULL AS has_assembled,
           r.response_assembled_blob_id, r.response_model, r.usage, r.response_meta,
           raw.request_codec, raw.request_template,
           raw.response_codec, raw.response_body, raw.response_pruned
    FROM requests r
    JOIN raw ON raw.request_id = r.id
    WHERE r.id = ?
  `).get(requestId) as RequestDetailRow | undefined;

  if (!row) {
    return null;
  }
  let responseAssembled: string | null = null;
  if (row.response_assembled_blob_id !== null) {
    const blobs = loadBlobsMap(db, [row.response_assembled_blob_id]);
    const buf = blobs.get(row.response_assembled_blob_id);
    if (buf !== undefined) {
      responseAssembled = buf.toString('utf-8');
    }
  }
  return {
    summary: toRequestSummary(row),
    requestBody: decodeTemplate(db, row.request_codec, row.request_template).toString('utf-8'),
    responseBody: decodeOptionalBody(row.response_codec, row.response_body),
    responseAssembled,
    responseMeta: parseJsonText(row.response_meta),
    responseBodyPruned: row.response_pruned === 1
  };
}

/** One page of logged decisions requests, newest first, without the raw bodies. */
export function listDecisions(db: Database.Database, page: DecisionsPage): DecisionsResponse {
  const rows = (
    page.before === null
      ? db.prepare(`
          SELECT ${DECISION_SUMMARY_COLUMNS}
          FROM decision_requests
          ORDER BY id DESC
          LIMIT ?
        `).all(page.limit + 1)
      : db.prepare(`
          SELECT ${DECISION_SUMMARY_COLUMNS}
          FROM decision_requests
          WHERE id < ?
          ORDER BY id DESC
          LIMIT ?
        `).all(page.before, page.limit + 1)
  ) as DecisionRow[];

  const hasMore = rows.length > page.limit;
  const pageRows = hasMore ? rows.slice(0, page.limit) : rows;
  const parsedBlobs = loadParsedBlobs(
    db,
    pageRows.flatMap((row) => [row.state_blob_id, row.questions_blob_id])
  );
  return {
    decisions: pageRows.map((row) => toDecisionSummary(row, parsedBlobs)),
    nextBefore: hasMore ? (pageRows.at(-1)?.id ?? null) : null,
    total: countDecisions(db)
  };
}

/** Number of logged decisions requests. */
export function countDecisions(db: Database.Database): number {
  const row = db.prepare('SELECT COUNT(*) AS total FROM decision_requests').get() as {
    total: number;
  };
  return row.total;
}

/** One decisions request with reconstructed raw request and decompressed response. */
export function getDecisionDetail(db: Database.Database, decisionId: number): DecisionDetail | null {
  const row = db
    .prepare(
      `SELECT d.id, d.ts, d.path, d.model, d.status, d.duration_ms, d.error, d.provider,
              d.attempts, d.state_blob_id, d.questions_blob_id, d.answers,
              d.response_model, d.usage,
              dr.request_codec, dr.request_template, dr.response_codec, dr.response_body
       FROM decision_requests d
       JOIN decision_raw dr ON dr.decision_id = d.id
       WHERE d.id = ?`
    )
    .get(decisionId) as DecisionDetailRow | undefined;

  if (!row) {
    return null;
  }
  const parsedBlobs = loadParsedBlobs(db, [row.state_blob_id, row.questions_blob_id]);
  return {
    summary: toDecisionSummary(row, parsedBlobs),
    requestBody: decodeTemplate(db, row.request_codec, row.request_template).toString('utf-8'),
    responseBody: decodeOptionalBody(row.response_codec, row.response_body)
  };
}
