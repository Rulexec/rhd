import type { ProxyLogsApi } from '../lib/api/ProxyLogsApi.js';
import { MAX_DECISIONS_PAGE_SIZE } from '../lib/api/schemas.js';
import type {
  DecisionSummary,
  DecisionsResponse
} from '../lib/api/schemas.js';
import { yieldPromise } from '../util/async.js';

/** A fetched decisions list: the rows on screen plus where the next page starts. */
export interface DecisionsListState {
  decisions: DecisionSummary[];
  nextBefore: number | null;
  total: number;
}

/**
 * Fetch the newest `count` decisions requests, page by page, oldest fetched
 * row last. A count above one page takes several requests (each at most
 * MAX_DECISIONS_PAGE_SIZE rows). The result has the shape of one API page.
 * Yield it from a store flow: `yield* fetchDecisionPages(api, count)`.
 */
export function* fetchDecisionPages(
  api: ProxyLogsApi,
  count: number
): Generator<unknown, DecisionsListState, unknown> {
  const decisions: DecisionSummary[] = [];
  let cursor: number | null = null;
  let total = 0;
  do {
    const limit = Math.min(Math.max(count - decisions.length, 1), MAX_DECISIONS_PAGE_SIZE);
    const page: DecisionsResponse = yield* yieldPromise(
      api.listDecisions({ limit, before: cursor })
    );
    decisions.push(...page.decisions);
    total = page.total;
    cursor = page.nextBefore;
  } while (decisions.length < count && cursor !== null);
  return { decisions, nextBefore: cursor, total };
}
