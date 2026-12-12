import { z } from 'zod';

/**
 * API contract between the Vite dev-server middleware (src/server/) and the
 * browser client. Single source of truth: the server maps DB rows to these
 * shapes, the client parses responses with the same schemas.
 */

/** One logged chat (chats table row + derived request count). */
export const ChatSummarySchema = z.object({
  id: z.number().int(),
  title: z.string(),
  model: z.string().nullable(),
  createdAt: z.string(),
  updatedAt: z.string(),
  requestCount: z.number().int().nonnegative()
});
export type ChatSummary = z.infer<typeof ChatSummarySchema>;

/**
 * What the reply said about itself (schema v4 columns, shared by completions and
 * Decisions requests). The proxy never asks the upstream for any of it: what
 * is present depends on the upstream and on the reply.
 */
const ReplyMetaFields = {
  /**
   * The `model` named by the reply — the one that actually served the request
   * (a dated version, the model a router picked, the answering provider's model
   * behind an `anyModel` alias). Null without a reply naming one.
   */
  responseModel: z.string().nullable(),
  /** The reply's `usage` as the upstream sent it, parsed; null when it has none. */
  usage: z.unknown(),
  /**
   * `usage.cost` as a number, in the upstream's unit (OpenRouter: credits,
   * pegged to USD). Null without a reported cost — nothing is ever estimated.
   */
  cost: z.number().nullable()
};

/** One logged request (requests table row, no bodies). */
export const RequestSummarySchema = z.object({
  id: z.number().int(),
  chatId: z.number().int(),
  ts: z.string(),
  method: z.string(),
  path: z.string(),
  /** The `model` as requested. */
  model: z.string().nullable(),
  stream: z.boolean(),
  status: z.number().int().nullable(),
  durationMs: z.number().int().nullable(),
  error: z.string().nullable(),
  hasAssembled: z.boolean(),
  ...ReplyMetaFields
});
export type RequestSummary = z.infer<typeof RequestSummarySchema>;

/**
 * One turn of the derived conversation view of a chat: a normalized row of the
 * logging `messages` table (schema v2). Projection columns parsed back into
 * values: `content` and `toolCalls` arrive as parsed JSON, not stored text.
 */
export const MessageTurnSchema = z.object({
  kind: z.literal('message'),
  /** 0-based position in the chat's message sequence (messages.seq). */
  seq: z.number().int().nonnegative(),
  role: z.string(),
  /** Captured from a request history or assembled from a response. */
  source: z.enum(['history', 'response']),
  /** OpenAI message content: string or array of parts — kept opaque, rendered client-side. */
  content: z.unknown(),
  /** Parsed tool_calls array (assistant turns); null when the row has none. */
  toolCalls: z.array(z.unknown()).nullable(),
  /** role=tool rows: the tool_call_id they answer. */
  toolCallId: z.string().nullable(),
  /** Optional name field (tool results, named participants). */
  name: z.string().nullable(),
  /** Request whose exchange produced the row. */
  requestId: z.number().int()
});
export type MessageTurn = z.infer<typeof MessageTurnSchema>;

/** Tail state: the chat's latest request is still in flight (no response row yet). */
export const PendingTurnSchema = z.object({
  kind: z.literal('pending'),
  requestId: z.number().int()
});
export type PendingTurn = z.infer<typeof PendingTurnSchema>;

/** Tail state: the chat's latest request failed proxy-side (requests.error). */
export const ErrorTurnSchema = z.object({
  kind: z.literal('error'),
  requestId: z.number().int(),
  error: z.string()
});
export type ErrorTurn = z.infer<typeof ErrorTurnSchema>;

export const ConversationTurnSchema = z.union([
  MessageTurnSchema,
  PendingTurnSchema,
  ErrorTurnSchema
]);
export type ConversationTurn = z.infer<typeof ConversationTurnSchema>;

/** GET /api/chats/:id response. */
export const ChatDetailSchema = z.object({
  chat: ChatSummarySchema,
  /** Oldest first (ORDER BY id ASC). */
  requests: z.array(RequestSummarySchema),
  /** Derived conversation: messages-table rows in seq order + a pending/error tail
   * for the latest request (see queries.ts). */
  conversation: z.array(ConversationTurnSchema)
});
export type ChatDetail = z.infer<typeof ChatDetailSchema>;

/** GET /api/requests/:id response. */
export const RequestDetailSchema = z.object({
  summary: RequestSummarySchema,
  /** Raw request body (pre-injection, byte-exact reconstructed) as UTF-8 text. */
  requestBody: z.string(),
  /** Raw response body (full SSE bytes for streams) as UTF-8 text; null while in flight or once pruned. */
  responseBody: z.string().nullable(),
  /** Assembled assistant message as stored (JSON text), null when unparseable/absent. */
  responseAssembled: z.string().nullable(),
  /** Preserved non-message response metadata (id, provider, created, choice finish reasons, ...); null when absent. */
  responseMeta: z.unknown(),
  /** True when raw streaming SSE bytes were dropped by 24-hour SSE retention cleanup. */
  responseBodyPruned: z.boolean()
});
export type RequestDetail = z.infer<typeof RequestDetailSchema>;

/** GET /api/chats response. */
export const ChatsResponseSchema = z.object({
  chats: z.array(ChatSummarySchema)
});
export type ChatsResponse = z.infer<typeof ChatsResponseSchema>;

/**
 * One logged decisions request (decision_requests table row, schema v3, no
 * bodies). `state`, `questions` and `answers` arrive as parsed JSON, not
 * stored text; each is null when the proxy stored NULL.
 */
export const DecisionSummarySchema = z.object({
  id: z.number().int(),
  ts: z.string(),
  path: z.string(),
  /** The client's `model` as requested: the anyModel alias or a listed model. */
  model: z.string().nullable(),
  /** HTTP status sent to the client; null while the request is in flight. */
  status: z.number().int().nullable(),
  durationMs: z.number().int().nullable(),
  /** `error.message` of a failed reply; null on success. */
  error: z.string().nullable(),
  /** The provider that answered; null when none did. */
  provider: z.string().nullable(),
  /** Providers tried; 0 when the proxy rejected the request. */
  attempts: z.number().int().nullable(),
  /** The request's `state`: a string, or an array mixing text with media parts. */
  state: z.unknown(),
  /** The request's `questions`: question key → question. */
  questions: z.unknown(),
  /** The reply's `answers`: question key → answer. */
  answers: z.unknown(),
  ...ReplyMetaFields
});
export type DecisionSummary = z.infer<typeof DecisionSummarySchema>;

/** Rows per page of the decisions list (the first page and every "load more"). */
export const DECISIONS_PAGE_SIZE = 100;

/** Largest page the list endpoint serves; a bigger `limit` is a 400. */
export const MAX_DECISIONS_PAGE_SIZE = 1000;

/**
 * Which page of the decisions list to fetch. `before` is the keyset cursor:
 * only rows with a lower id are returned, so requests logged while the user
 * scrolls cannot shift rows between pages.
 */
export interface DecisionsPage {
  /** Rows to return, 1..MAX_DECISIONS_PAGE_SIZE. */
  limit: number;
  /** The id of the last row already fetched, or null for the newest rows. */
  before: number | null;
}

/** GET /api/decisions response (query: `limit`, `before` — see DecisionsPage). */
export const DecisionsResponseSchema = z.object({
  /** One page, newest first (ORDER BY id DESC). At most `limit` rows. */
  decisions: z.array(DecisionSummarySchema),
  /** Cursor for the next page (the lowest id in `decisions`), or null when the list ended. */
  nextBefore: z.number().int().nullable(),
  /** Logged requests in total, whatever the page. */
  total: z.number().int().nonnegative()
});
export type DecisionsResponse = z.infer<typeof DecisionsResponseSchema>;

/** GET /api/decisions/:id response. */
export const DecisionDetailSchema = z.object({
  summary: DecisionSummarySchema,
  /** Raw request body (exactly as received) as UTF-8 text, lossy on invalid bytes. */
  requestBody: z.string(),
  /** Raw JSON reply (exactly as sent) as UTF-8 text; null while in flight. */
  responseBody: z.string().nullable()
});
export type DecisionDetail = z.infer<typeof DecisionDetailSchema>;

/** Error envelope for 404/500 responses. */
export const ApiErrorSchema = z.object({
  error: z.string()
});
export type ApiErrorBody = z.infer<typeof ApiErrorSchema>;
