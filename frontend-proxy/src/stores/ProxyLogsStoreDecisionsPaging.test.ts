import { describe, it, expect, vi, beforeEach } from 'vitest';
import { ProxyLogsStore } from './ProxyLogsStore.js';
import type { ProxyLogsApi } from '../lib/api/ProxyLogsApi.js';
import {
  DECISIONS_PAGE_SIZE,
  MAX_DECISIONS_PAGE_SIZE
} from '../lib/api/schemas.js';
import type {
  DecisionSummary,
  DecisionsPage,
  DecisionsResponse
} from '../lib/api/schemas.js';

/**
 * Lazy loading of the Decisions tab state of ProxyLogsStore: loadMoreDecisions
 * appends older pages, refresh reloads as many rows as are on screen. (The rest
 * of the decisions state is covered by ProxyLogsStoreDecisions.test.ts.)
 */

function decision(id: number): DecisionSummary {
  return {
    id,
    ts: '2026-11-27T10:00:00Z',
    path: '/decisions',
    model: 'any',
    status: 200,
    durationMs: 42,
    error: null,
    provider: 'alpha',
    attempts: 1,
    state: 'charged twice',
    questions: { refund: { type: 'noul', instructions: 'money back?' } },
    answers: { refund: { type: 'noul', noul: 0.8 } },
    responseModel: null,
    usage: null,
    cost: null
  };
}

/** Ids `from` down to `to`, the order of the list (newest first). */
function rows(from: number, to: number): DecisionSummary[] {
  const result: DecisionSummary[] = [];
  for (let id = from; id >= to; id--) {
    result.push(decision(id));
  }
  return result;
}

function page(
  decisions: DecisionSummary[],
  nextBefore: number | null,
  total: number
): DecisionsResponse {
  return { decisions, nextBefore, total };
}

function deferred<T>(): {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (error: unknown) => void;
} {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/**
 * A fake list endpoint over `all`: the rows below `before`, at most `limit`
 * of them, with the cursor of the next page — the contract the store relies on.
 */
function servePage(all: DecisionSummary[], { limit, before }: DecisionsPage): DecisionsResponse {
  const older = all.filter((decision) => before === null || decision.id < before);
  const hasMore = older.length > limit;
  const decisions = hasMore ? older.slice(0, limit) : older;
  return page(decisions, hasMore ? decisions.at(-1)!.id : null, all.length);
}

const FIRST_PAGE_IDS = Array.from({ length: DECISIONS_PAGE_SIZE }, (_, i) => 102 - i);

describe('ProxyLogsStore — decisions lazy loading', () => {
  let store: ProxyLogsStore;
  let mockApi: ProxyLogsApi;
  /** Every logged request, newest first; tests add to its head. */
  let all: DecisionSummary[];

  beforeEach(() => {
    all = rows(102, 1);
    mockApi = {
      listChats: vi.fn().mockResolvedValue({ chats: [] }),
      getChatDetail: vi.fn(),
      getRequestDetail: vi.fn(),
      listDecisions: vi.fn().mockImplementation((query: DecisionsPage) =>
        Promise.resolve(servePage(all, query))
      ),
      getDecisionDetail: vi.fn()
    } as unknown as ProxyLogsApi;

    store = new ProxyLogsStore({ api: mockApi });
  });

  const listDecisions = () => vi.mocked(mockApi.listDecisions);

  describe('loadDecisions', () => {
    it('should keep the cursor and the total of the first page', async () => {
      await store.loadDecisions();

      expect(store.decisions.map((d) => d.id)).toEqual(FIRST_PAGE_IDS);
      expect(store.decisionsCursor).toBe(3);
      expect(store.decisionsTotal).toBe(102);
      expect(store.hasMoreDecisions).toBe(true);
      expect(listDecisions()).toHaveBeenCalledWith({ limit: DECISIONS_PAGE_SIZE, before: null });
    });
  });

  describe('loadMoreDecisions', () => {
    it('should append the page fetched before the cursor, oldest last', async () => {
      await store.loadDecisions();

      await store.loadMoreDecisions();

      expect(listDecisions()).toHaveBeenLastCalledWith({
        limit: DECISIONS_PAGE_SIZE,
        before: 3
      });
      expect(store.decisions.map((d) => d.id)).toEqual([...FIRST_PAGE_IDS, 2, 1]);
      expect(store.decisionsCursor).toBe(null);
      expect(store.decisionsTotal).toBe(102);
      expect(store.hasMoreDecisions).toBe(false);
      expect(store.decisionsLoadingMore).toBe(false);
      expect(store.decisionsError).toBe(null);
    });

    it('should toggle decisionsLoadingMore while the page is in flight', async () => {
      await store.loadDecisions();
      const pending = deferred<DecisionsResponse>();
      listDecisions().mockReturnValueOnce(pending.promise);

      const flow = store.loadMoreDecisions();
      expect(store.decisionsLoadingMore).toBe(true);

      pending.resolve(page(rows(2, 1), null, 102));
      await flow;
      expect(store.decisionsLoadingMore).toBe(false);
    });

    it('should not fetch a second page while one is in flight', async () => {
      await store.loadDecisions();
      const pending = deferred<DecisionsResponse>();
      listDecisions().mockReturnValueOnce(pending.promise);

      const flow = store.loadMoreDecisions();
      await store.loadMoreDecisions();

      expect(listDecisions()).toHaveBeenCalledTimes(2);

      pending.resolve(page(rows(2, 1), null, 102));
      await flow;
    });

    it('should be a no-op once the list ended', async () => {
      await store.loadDecisions();
      await store.loadMoreDecisions();

      await store.loadMoreDecisions();

      expect(listDecisions()).toHaveBeenCalledTimes(2);
      expect(store.decisions).toHaveLength(102);
    });

    it('should be a no-op before the list was loaded', async () => {
      await store.loadMoreDecisions();

      expect(listDecisions()).not.toHaveBeenCalled();
    });

    it('should keep the rows on screen and report a failure as a load-more error', async () => {
      await store.loadDecisions();
      listDecisions().mockRejectedValueOnce(new Error('page boom'));

      await store.loadMoreDecisions();

      expect(store.decisions.map((d) => d.id)).toEqual(FIRST_PAGE_IDS);
      expect(store.decisionsCursor).toBe(3);
      expect(store.hasMoreDecisions).toBe(true);
      expect(store.decisionsLoadMoreError).toBe('page boom');
      expect(store.decisionsError).toBe(null);
      expect(store.decisionsLoadingMore).toBe(false);
    });

    it('should load the page on a retry after a failure and clear the error', async () => {
      await store.loadDecisions();
      listDecisions().mockRejectedValueOnce(new Error('page boom'));
      await store.loadMoreDecisions();
      expect(store.decisionsLoadMoreError).toBe('page boom');

      await store.loadMoreDecisions();

      expect(store.decisionsLoadMoreError).toBe(null);
      expect(store.decisions).toHaveLength(102);
    });

    it('should drop a page fetched against a list that a refresh replaced meanwhile', async () => {
      await store.loadDecisions();
      const stale = deferred<DecisionsResponse>();
      listDecisions().mockReturnValueOnce(stale.promise);
      const loadMore = store.loadMoreDecisions();

      // Refresh answers first: two new requests came in.
      all = [...rows(104, 103), ...all];
      await store.refresh();

      stale.resolve(page(rows(2, 1), null, 102));
      await loadMore;

      expect(store.decisions[0]!.id).toBe(104);
      expect(store.decisions).toHaveLength(DECISIONS_PAGE_SIZE);
      expect(store.decisionsCursor).toBe(5);
      expect(store.decisionsTotal).toBe(104);
      expect(store.decisionsLoadingMore).toBe(false);
    });

    it('should not surface a failure of a page dropped by a refresh', async () => {
      await store.loadDecisions();
      const stale = deferred<DecisionsResponse>();
      listDecisions().mockReturnValueOnce(stale.promise);
      const loadMore = store.loadMoreDecisions();

      await store.refresh();

      stale.reject(new Error('page boom'));
      await loadMore;

      expect(store.decisionsLoadMoreError).toBe(null);
      expect(store.decisionsError).toBe(null);
    });
  });

  describe('refresh', () => {
    it('should reload as many rows as are on screen, page by page above MAX_DECISIONS_PAGE_SIZE', async () => {
      const bigPage = (from: number, nextBefore: number | null): DecisionsResponse =>
        page(rows(from, from - MAX_DECISIONS_PAGE_SIZE + 1), nextBefore, 3000);
      listDecisions().mockResolvedValueOnce(bigPage(MAX_DECISIONS_PAGE_SIZE * 2, MAX_DECISIONS_PAGE_SIZE + 1));
      listDecisions().mockResolvedValueOnce(bigPage(MAX_DECISIONS_PAGE_SIZE, null));
      await store.loadDecisions();
      await store.loadMoreDecisions();
      expect(store.decisions).toHaveLength(MAX_DECISIONS_PAGE_SIZE * 2);
      listDecisions().mockClear();

      // A third page exists now; only the two on screen are reloaded.
      listDecisions().mockResolvedValueOnce(
        bigPage(MAX_DECISIONS_PAGE_SIZE * 3, MAX_DECISIONS_PAGE_SIZE * 2 + 1)
      );
      listDecisions().mockResolvedValueOnce(
        bigPage(MAX_DECISIONS_PAGE_SIZE * 2, MAX_DECISIONS_PAGE_SIZE + 1)
      );
      await store.refresh();

      expect(listDecisions().mock.calls).toEqual([
        [{ limit: MAX_DECISIONS_PAGE_SIZE, before: null }],
        [{ limit: MAX_DECISIONS_PAGE_SIZE, before: MAX_DECISIONS_PAGE_SIZE * 2 + 1 }]
      ]);
      expect(store.decisions).toHaveLength(MAX_DECISIONS_PAGE_SIZE * 2);
      expect(store.decisions[0]!.id).toBe(MAX_DECISIONS_PAGE_SIZE * 3);
      expect(store.decisionsCursor).toBe(MAX_DECISIONS_PAGE_SIZE + 1);
      expect(store.decisionsTotal).toBe(3000);
    });

    it('should clear a load-more error and resume the list', async () => {
      await store.loadDecisions();
      listDecisions().mockRejectedValueOnce(new Error('page boom'));
      await store.loadMoreDecisions();
      expect(store.decisionsLoadMoreError).toBe('page boom');

      await store.refresh();

      expect(store.decisionsLoadMoreError).toBe(null);
      expect(store.decisionsCursor).toBe(3);
    });
  });
});
