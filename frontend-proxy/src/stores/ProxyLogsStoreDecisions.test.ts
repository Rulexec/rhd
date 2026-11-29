import { describe, it, expect, vi, beforeEach } from 'vitest';
import { ProxyLogsStore } from './ProxyLogsStore.js';
import { ApiError } from '../lib/api/ProxyLogsApi.js';
import type { ProxyLogsApi } from '../lib/api/ProxyLogsApi.js';
import type {
  DecisionDetail,
  DecisionsResponse,
  DecisionSummary
} from '../lib/api/schemas.js';

/**
 * Unit tests for the Decisions tab state of ProxyLogsStore (the chats state is
 * covered by ProxyLogsStore.test.ts).
 */

function decision(id: number, overrides: Partial<DecisionSummary> = {}): DecisionSummary {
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
    cost: null,
    ...overrides
  };
}

function decisionDetail(id: number, overrides: Partial<DecisionDetail> = {}): DecisionDetail {
  return {
    summary: decision(id),
    requestBody: `{"model":"any","n":${id}}`,
    responseBody: '{"answers":{"refund":{"noul":0.8}}}',
    ...overrides
  };
}

/** One API page as the middleware serves it; `nextBefore` null = the list ended. */
function page(decisions: DecisionSummary[], nextBefore: number | null = null): DecisionsResponse {
  return { decisions, nextBefore, total: decisions.length };
}

function deferred<T>(): { promise: Promise<T>; resolve: (value: T) => void } {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

/** Lets every microtask queued so far run (a flow started by setView cannot be awaited directly). */
function flush(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

describe('ProxyLogsStore — Decisions tab', () => {
  let store: ProxyLogsStore;
  let mockApi: ProxyLogsApi;

  beforeEach(() => {
    mockApi = {
      listChats: vi.fn().mockResolvedValue({ chats: [] }),
      getChatDetail: vi.fn(),
      getRequestDetail: vi.fn(),
      listDecisions: vi.fn().mockResolvedValue(page([decision(1), decision(2)])),
      getDecisionDetail: vi.fn().mockImplementation((id: number) =>
        Promise.resolve(decisionDetail(id))
      )
    } as unknown as ProxyLogsApi;

    store = new ProxyLogsStore({ api: mockApi });
  });

  it('should initialize on the chats view with empty decisions state', () => {
    expect(store.activeView).toBe('chats');
    expect(store.decisions).toEqual([]);
    expect(store.hasDecisions).toBe(false);
    expect(store.decisionsLoaded).toBe(false);
    expect(store.decisionsLoading).toBe(false);
    expect(store.decisionsError).toBe(null);
    expect(store.decisionsCursor).toBe(null);
    expect(store.decisionsTotal).toBe(null);
    expect(store.hasMoreDecisions).toBe(false);
    expect(store.decisionsLoadingMore).toBe(false);
    expect(store.decisionsLoadMoreError).toBe(null);
    expect(store.selectedDecisionId).toBe(null);
    expect(store.decisionDetail).toBe(null);
    expect(store.refreshing).toBe(false);
  });

  describe('setView', () => {
    it('should load the decisions list the first time the tab is opened', async () => {
      store.setView('decisions');

      expect(store.activeView).toBe('decisions');
      expect(mockApi.listDecisions).toHaveBeenCalledTimes(1);
      expect(store.decisionsLoading).toBe(true);

      await flush();

      expect(store.decisionsLoading).toBe(false);
      expect(store.decisions.map((d) => d.id)).toEqual([1, 2]);
      expect(store.hasDecisions).toBe(true);
      expect(store.decisionsLoaded).toBe(true);
      expect(store.decisionsError).toBe(null);
    });

    it('should load once: later switches do not refetch', async () => {
      store.setView('decisions');
      await flush();

      store.setView('chats');
      store.setView('decisions');
      store.setView('chats');
      await flush();

      expect(store.activeView).toBe('chats');
      expect(mockApi.listDecisions).toHaveBeenCalledTimes(1);
      expect(store.decisions).toHaveLength(2);
    });

    it('should not start a second load while the first is still in flight', async () => {
      const pending = deferred<DecisionsResponse>();
      vi.mocked(mockApi.listDecisions).mockReturnValueOnce(pending.promise);

      store.setView('decisions');
      store.setView('chats');
      store.setView('decisions');

      expect(mockApi.listDecisions).toHaveBeenCalledTimes(1);
      pending.resolve(page([]));
      await flush();
      expect(store.decisionsLoaded).toBe(true);
      expect(store.decisionsLoading).toBe(false);
    });

    it('should fetch nothing when the chats tab is selected', () => {
      store.setView('chats');

      expect(store.activeView).toBe('chats');
      expect(mockApi.listDecisions).not.toHaveBeenCalled();
      expect(mockApi.listChats).not.toHaveBeenCalled();
    });
  });

  describe('loadDecisions', () => {
    it('should populate the list and toggle decisionsLoading', async () => {
      const pending = deferred<DecisionsResponse>();
      vi.mocked(mockApi.listDecisions).mockReturnValueOnce(pending.promise);

      const flow = store.loadDecisions();
      expect(store.decisionsLoading).toBe(true);

      pending.resolve(page([decision(1)]));
      await flow;

      expect(store.decisions).toHaveLength(1);
      expect(store.decisionsLoaded).toBe(true);
      expect(store.decisionsLoading).toBe(false);
      expect(store.decisionsError).toBe(null);
    });

    it('should set decisionsError (not chatsError) and keep the list on failure', async () => {
      vi.mocked(mockApi.listDecisions).mockRejectedValueOnce(new Error('decisions boom'));

      await store.loadDecisions();

      expect(store.decisionsError).toBe('decisions boom');
      expect(store.chatsError).toBe(null);
      expect(store.decisionsLoading).toBe(false);
      expect(store.decisionsLoaded).toBe(false);
      expect(store.decisions).toEqual([]);
    });

    it('should clear a previous error on the next successful load', async () => {
      vi.mocked(mockApi.listDecisions).mockRejectedValueOnce(new Error('decisions boom'));
      await store.loadDecisions();
      expect(store.decisionsError).toBe('decisions boom');

      await store.loadDecisions();

      expect(store.decisionsError).toBe(null);
      expect(store.decisionsLoaded).toBe(true);
    });
  });

  describe('openDecision', () => {
    it('should select the decision and load its detail', async () => {
      await store.openDecision(7);

      expect(store.selectedDecisionId).toBe(7);
      expect(mockApi.getDecisionDetail).toHaveBeenCalledWith(7);
      expect(store.decisionDetail?.summary.id).toBe(7);
    });

    it('should apply the detail only while the selection still targets the id', async () => {
      const pending = deferred<DecisionDetail>();
      vi.mocked(mockApi.getDecisionDetail).mockReturnValueOnce(pending.promise);

      const flow = store.openDecision(7);
      expect(store.selectedDecisionId).toBe(7);
      expect(store.decisionDetail).toBe(null);

      // Re-target mid-flight: the late answer for 7 must not be applied.
      await store.openDecision(8);
      pending.resolve(decisionDetail(7));
      await flow;

      expect(store.selectedDecisionId).toBe(8);
      expect(store.decisionDetail?.summary.id).toBe(8);
    });

    it('should not resurrect the detail after closeDecision', async () => {
      const pending = deferred<DecisionDetail>();
      vi.mocked(mockApi.getDecisionDetail).mockReturnValueOnce(pending.promise);

      const flow = store.openDecision(7);
      store.closeDecision();
      pending.resolve(decisionDetail(7));
      await flow;

      expect(store.selectedDecisionId).toBe(null);
      expect(store.decisionDetail).toBe(null);
    });

    it('should route a failure to decisionsError', async () => {
      vi.mocked(mockApi.getDecisionDetail).mockRejectedValueOnce(new Error('detail boom'));

      await store.openDecision(7);

      expect(store.decisionsError).toBe('detail boom');
      expect(store.chatsError).toBe(null);
      expect(store.decisionDetail).toBe(null);
    });
  });

  describe('closeDecision', () => {
    it('should clear the decision selection and keep the list and the chat selection', async () => {
      await store.loadDecisions();
      store.selectedChatId = 3;
      await store.openDecision(2);

      store.closeDecision();

      expect(store.selectedDecisionId).toBe(null);
      expect(store.decisionDetail).toBe(null);
      expect(store.decisions).toHaveLength(2);
      expect(store.decisionsLoaded).toBe(true);
      expect(store.selectedChatId).toBe(3);
    });
  });

  describe('refresh', () => {
    it('should not touch the decisions list before it was ever loaded', async () => {
      await store.refresh();

      expect(mockApi.listChats).toHaveBeenCalledTimes(1);
      expect(mockApi.listDecisions).not.toHaveBeenCalled();
      expect(store.decisionsLoaded).toBe(false);
      expect(store.refreshing).toBe(false);
    });

    it('should reload the decisions list once loaded, alongside the chats', async () => {
      await store.loadDecisions();
      vi.mocked(mockApi.listDecisions).mockResolvedValueOnce(
        page([decision(3), decision(2), decision(1)])
      );

      await store.refresh();

      expect(mockApi.listChats).toHaveBeenCalledTimes(1);
      expect(mockApi.listDecisions).toHaveBeenCalledTimes(2);
      // As many rows as were on screen, from the top of the list.
      expect(mockApi.listDecisions).toHaveBeenLastCalledWith({ limit: 2, before: null });
      expect(store.decisions.map((d) => d.id)).toEqual([3, 2, 1]);
      expect(store.refreshing).toBe(false);
    });

    it('should keep an existing selection and refresh its detail', async () => {
      await store.loadDecisions();
      await store.openDecision(2);
      vi.mocked(mockApi.listDecisions).mockResolvedValueOnce(
        page([decision(2), decision(1)])
      );
      vi.mocked(mockApi.getDecisionDetail).mockResolvedValueOnce(
        decisionDetail(2, { responseBody: '{"refreshed":true}' })
      );

      await store.refresh();

      expect(store.selectedDecisionId).toBe(2);
      expect(store.decisionDetail?.responseBody).toBe('{"refreshed":true}');
      expect(mockApi.getDecisionDetail).toHaveBeenCalledTimes(2);
    });

    it('should close a selection that vanished from the refreshed list', async () => {
      await store.loadDecisions();
      await store.openDecision(2);
      vi.mocked(mockApi.listDecisions).mockResolvedValueOnce(page([decision(1)]));

      await store.refresh();

      expect(store.selectedDecisionId).toBe(null);
      expect(store.decisionDetail).toBe(null);
      expect(mockApi.getDecisionDetail).toHaveBeenCalledTimes(1); // not refetched
      expect(store.decisionsError).toBe(null);
    });

    it('should close the selection without an error when its detail is a 404 mid-refresh', async () => {
      await store.loadDecisions();
      await store.openDecision(2);
      vi.mocked(mockApi.getDecisionDetail).mockRejectedValueOnce(
        new ApiError('decision not found', 404)
      );

      await store.refresh();

      expect(store.selectedDecisionId).toBe(null);
      expect(store.decisionDetail).toBe(null);
      expect(store.decisionsError).toBe(null);
      expect(store.chatsError).toBe(null);
    });

    it('should route a decisions failure to decisionsError, not chatsError', async () => {
      await store.loadDecisions();
      await store.openDecision(2);
      vi.mocked(mockApi.listDecisions).mockRejectedValueOnce(
        new ApiError('internal error', 500)
      );

      await store.refresh();

      expect(store.decisionsError).toBe('internal error');
      expect(store.chatsError).toBe(null);
      expect(store.selectedDecisionId).toBe(2);
      expect(store.refreshing).toBe(false);
    });

    it('should route a chat failure to chatsError, not decisionsError', async () => {
      await store.loadDecisions();
      vi.mocked(mockApi.listChats).mockRejectedValueOnce(new Error('chats boom'));
      vi.mocked(mockApi.listDecisions).mockResolvedValueOnce(page([decision(9)]));

      await store.refresh();

      expect(store.chatsError).toBe('chats boom');
      expect(store.decisionsError).toBe(null);
      expect(store.decisions.map((d) => d.id)).toEqual([9]);
      expect(store.refreshing).toBe(false);
    });

    it('should clear a previous decisionsError after a successful refresh', async () => {
      await store.loadDecisions();
      vi.mocked(mockApi.listDecisions).mockRejectedValueOnce(new Error('decisions boom'));
      await store.refresh();
      expect(store.decisionsError).toBe('decisions boom');

      await store.refresh();

      expect(store.decisionsError).toBe(null);
    });
  });
});
