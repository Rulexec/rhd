import type { IncomingMessage, ServerResponse } from 'node:http';
import type { Connect } from 'vite';
import {
  ChatDetailSchema,
  ChatsResponseSchema,
  DecisionDetailSchema,
  DecisionsResponseSchema,
  MAX_DECISIONS_PAGE_SIZE,
  DECISIONS_PAGE_SIZE,
  RequestDetailSchema
} from '../lib/api/schemas.js';
import type { DecisionsPage } from '../lib/api/schemas.js';
import type { LogsDb } from './db.js';
import {
  getChatDetail,
  getDecisionDetail,
  getRequestDetail,
  listChats,
  listDecisions
} from './queries.js';

/** One matched API route, with the id a detail route extracted from the path. */
export type ApiRoute =
  | { route: 'chats' }
  | { route: 'chat-detail'; chatId: number }
  | { route: 'request-detail'; requestId: number }
  | { route: 'decisions' }
  | { route: 'decision-detail'; decisionId: number };

/**
 * Pure route matcher, separated for unit testing.
 * Returns undefined when the path matches no route.
 */
export function matchApiRoute(pathname: string): ApiRoute | undefined {
  if (pathname === '/api/chats') {
    return { route: 'chats' };
  }
  if (pathname === '/api/decisions') {
    return { route: 'decisions' };
  }
  let match = /^\/api\/chats\/(\d+)$/.exec(pathname);
  if (match) {
    return { route: 'chat-detail', chatId: Number(match[1]) };
  }
  match = /^\/api\/requests\/(\d+)$/.exec(pathname);
  if (match) {
    return { route: 'request-detail', requestId: Number(match[1]) };
  }
  match = /^\/api\/decisions\/(\d+)$/.exec(pathname);
  if (match) {
    return { route: 'decision-detail', decisionId: Number(match[1]) };
  }
  return undefined;
}

/**
 * Query of the decisions list route, separated for unit testing.
 * `limit` defaults to DECISIONS_PAGE_SIZE and is capped at MAX_DECISIONS_PAGE_SIZE;
 * `before` is the keyset cursor. Returns the page, or the message of the 400.
 */
export function parseDecisionsPage(params: URLSearchParams): DecisionsPage | string {
  const limitRaw = params.get('limit');
  const limit = limitRaw === null ? DECISIONS_PAGE_SIZE : Number(limitRaw);
  if (!Number.isInteger(limit) || limit < 1 || limit > MAX_DECISIONS_PAGE_SIZE) {
    return `limit must be an integer between 1 and ${MAX_DECISIONS_PAGE_SIZE}, got "${limitRaw}"`;
  }
  const beforeRaw = params.get('before');
  const before = beforeRaw === null ? null : Number(beforeRaw);
  if (before !== null && (!Number.isInteger(before) || before < 1)) {
    return `before must be a positive integer (the id of the last row you have), got "${beforeRaw}"`;
  }
  return { limit, before };
}

function sendJson(res: ServerResponse, status: number, body: unknown): void {
  res.statusCode = status;
  res.setHeader('content-type', 'application/json; charset=utf-8');
  res.end(JSON.stringify(body));
}

function sendError(res: ServerResponse, status: number, message: string): void {
  sendJson(res, status, { error: message });
}

/**
 * Connect middleware serving the read-only proxy-logs API.
 * Only GET is supported; every failure is a JSON error envelope.
 */
export function createApiMiddleware(db: LogsDb): Connect.NextHandleFunction {
  return (req: IncomingMessage, res: ServerResponse, next) => {
    const url = new URL(req.url ?? '/', 'http://localhost');
    if (!url.pathname.startsWith('/api/')) {
      next();
      return;
    }

    if (req.method !== 'GET') {
      sendError(res, 405, `method ${req.method} not supported (read-only API)`);
      return;
    }

    const matched = matchApiRoute(url.pathname);
    if (!matched) {
      sendError(res, 404, `unknown API route: ${url.pathname}`);
      return;
    }

    try {
      // Final schemas validate what we hand out matches the contract.
      switch (matched.route) {
        case 'chats':
          sendJson(res, 200, ChatsResponseSchema.parse({ chats: listChats(db.raw) }));
          break;
        case 'chat-detail': {
          const detail = getChatDetail(db.raw, matched.chatId);
          if (detail === null) {
            sendError(res, 404, `chat ${matched.chatId} not found`);
          } else {
            sendJson(res, 200, ChatDetailSchema.parse(detail));
          }
          break;
        }
        case 'request-detail': {
          const detail = getRequestDetail(db.raw, matched.requestId);
          if (detail === null) {
            sendError(res, 404, `request ${matched.requestId} not found`);
          } else {
            sendJson(res, 200, RequestDetailSchema.parse(detail));
          }
          break;
        }
        case 'decisions': {
          const page = parseDecisionsPage(url.searchParams);
          if (typeof page === 'string') {
            sendError(res, 400, page);
          } else {
            sendJson(res, 200, DecisionsResponseSchema.parse(listDecisions(db.raw, page)));
          }
          break;
        }
        case 'decision-detail': {
          const detail = getDecisionDetail(db.raw, matched.decisionId);
          if (detail === null) {
            sendError(res, 404, `decision ${matched.decisionId} not found`);
          } else {
            sendJson(res, 200, DecisionDetailSchema.parse(detail));
          }
          break;
        }
      }
    } catch (error) {
      sendError(
        res,
        500,
        error instanceof Error ? error.message : 'internal server error'
      );
    }
  };
}
