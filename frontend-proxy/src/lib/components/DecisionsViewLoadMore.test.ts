import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, cleanup, fireEvent } from '@testing-library/svelte';
import DecisionsViewHarness from './DecisionsViewHarness.svelte';
import type { ProxyLogsStore } from '../../stores/ProxyLogsStore.js';
import type { DecisionSummary } from '../api/schemas.js';

/**
 * The lazy-loading footer of DecisionsView: older rows are fetched when the
 * footer comes near the viewport, or by its "Load more" button. (The table
 * itself is covered by DecisionsView.test.ts.)
 */

const decision = (id: number): DecisionSummary => ({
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
  questions: {},
  answers: {},
  responseModel: null,
  usage: null,
  cost: null
});

/**
 * Records every observer the view creates. jsdom has no IntersectionObserver;
 * a test drives one by hand through `intersect()` to scroll the footer into
 * and out of view.
 */
class IntersectionObserverStub {
  static instances: IntersectionObserverStub[] = [];

  constructor(
    public callback: IntersectionObserverCallback,
    public options?: IntersectionObserverInit
  ) {
    IntersectionObserverStub.instances.push(this);
  }

  observe(): void {}
  unobserve(): void {}
  takeRecords(): IntersectionObserverEntry[] {
    return [];
  }
  disconnect(): void {}

  /** Deliver a (non-)intersection of the footer to the view. */
  intersect(isIntersecting: boolean): void {
    this.callback(
      [{ isIntersecting } as IntersectionObserverEntry],
      this as unknown as IntersectionObserver
    );
  }
}

/** A store whose list is loaded, with `more` rows left to fetch or not. */
function createMockStore(options: {
  more?: boolean;
  total?: number;
  loadingMore?: boolean;
  loadMoreError?: string | null;
}) {
  const loadMoreDecisions = vi.fn().mockResolvedValue(undefined);
  const mockStore = {
    _decisions: [decision(2), decision(1)],
    decisionsLoading: false,
    decisionsError: null,
    decisionsLoadingMore: options.loadingMore ?? false,
    decisionsLoadMoreError: options.loadMoreError ?? null,
    decisionsTotal: options.total ?? 10234,
    decisionsCursor: options.more === false ? null : 3,
    selectedDecisionId: null,
    decisionDetail: null,
    get decisions() {
      return [...this._decisions];
    },
    get hasDecisions() {
      return true;
    },
    get hasMoreDecisions() {
      return this.decisionsCursor !== null;
    },
    openDecision: vi.fn().mockResolvedValue(undefined),
    closeDecision: vi.fn(),
    loadMoreDecisions
  };
  return { store: mockStore as unknown as ProxyLogsStore, loadMoreDecisions };
}

async function flush(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

/** The footer `td`, if the view renders one. */
function footer(container: HTMLElement): HTMLElement | null {
  return container.querySelector('[data-testid="decisions-more"]');
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  IntersectionObserverStub.instances = [];
});

describe('DecisionsView lazy loading', () => {
  it('should render no footer once the list is fully loaded', () => {
    const { store } = createMockStore({ more: false });

    const { container } = render(DecisionsViewHarness, { props: { store } });

    expect(footer(container)).toBeNull();
    expect(container.querySelector('[data-testid="decisions-load-more"]')).toBeNull();
  });

  it('should show how many of the total rows are on screen and a Load more button', () => {
    const { store } = createMockStore({ total: 10234 });

    const { container, getByTestId, getByText } = render(DecisionsViewHarness, {
      props: { store }
    });

    expect(getByText('2 of 10234 requests shown')).toBeTruthy();
    expect(getByTestId('decisions-load-more')).toBeTruthy();
    // The footer is the last row of the table, after every request.
    const rows = container.querySelectorAll('tbody > tr');
    expect(rows[rows.length - 1]!.querySelector('[data-testid="decisions-more"]')).toBeTruthy();
  });

  it('should load the next page when Load more is clicked', async () => {
    const { store, loadMoreDecisions } = createMockStore({});

    const { getByTestId } = render(DecisionsViewHarness, { props: { store } });
    await fireEvent.click(getByTestId('decisions-load-more'));

    expect(loadMoreDecisions).toHaveBeenCalledTimes(1);
  });

  it('should replace the footer by a loading note while a page is in flight', () => {
    const { store, loadMoreDecisions } = createMockStore({ loadingMore: true });

    const { container, getByTestId, queryByTestId } = render(DecisionsViewHarness, {
      props: { store }
    });

    expect(getByTestId('decisions-more-loading').textContent).toContain('Loading more...');
    expect(queryByTestId('decisions-load-more')).toBeNull();
    expect(container.querySelectorAll('[data-testid="decision-row"]')).toHaveLength(2);
    expect(loadMoreDecisions).not.toHaveBeenCalled();
  });

  it('should keep the rows and offer a Retry when loading more failed', async () => {
    const { store, loadMoreDecisions } = createMockStore({ loadMoreError: 'page boom' });

    const { container, getByTestId } = render(DecisionsViewHarness, { props: { store } });

    expect(getByTestId('decisions-more-error').textContent).toContain('Failed to load more: page boom');
    expect(container.querySelectorAll('[data-testid="decision-row"]')).toHaveLength(2);

    await fireEvent.click(getByTestId('decisions-retry'));

    expect(loadMoreDecisions).toHaveBeenCalledTimes(1);
  });

  describe('scrolling', () => {
    it('should watch the footer against the table scroll container', () => {
      vi.stubGlobal('IntersectionObserver', IntersectionObserverStub);
      const { store } = createMockStore({});

      const { container } = render(DecisionsViewHarness, { props: { store } });

      expect(IntersectionObserverStub.instances).toHaveLength(1);
      expect(IntersectionObserverStub.instances[0]!.options?.root).toBe(
        container.querySelector('.decisions-scroll')
      );
    });

    it('should load the next page when the footer comes into view', async () => {
      vi.stubGlobal('IntersectionObserver', IntersectionObserverStub);
      const { store, loadMoreDecisions } = createMockStore({});

      render(DecisionsViewHarness, { props: { store } });
      expect(loadMoreDecisions).not.toHaveBeenCalled();

      IntersectionObserverStub.instances[0]!.intersect(true);
      await flush();

      expect(loadMoreDecisions).toHaveBeenCalledTimes(1);
    });

    it('should not load while the footer is out of view', async () => {
      vi.stubGlobal('IntersectionObserver', IntersectionObserverStub);
      const { store, loadMoreDecisions } = createMockStore({});

      render(DecisionsViewHarness, { props: { store } });
      IntersectionObserverStub.instances[0]!.intersect(false);
      await flush();

      expect(loadMoreDecisions).not.toHaveBeenCalled();
    });

    it('should not load on a footer in view after an error, until Retry is pressed', async () => {
      vi.stubGlobal('IntersectionObserver', IntersectionObserverStub);
      const { store, loadMoreDecisions } = createMockStore({ loadMoreError: 'page boom' });

      const { getByTestId } = render(DecisionsViewHarness, { props: { store } });
      IntersectionObserverStub.instances.forEach((observer) => observer.intersect(true));
      await flush();

      expect(loadMoreDecisions).not.toHaveBeenCalled();

      await fireEvent.click(getByTestId('decisions-retry'));

      expect(loadMoreDecisions).toHaveBeenCalledTimes(1);
    });

    it('should stop watching the footer when the list is unmounted', () => {
      vi.stubGlobal('IntersectionObserver', IntersectionObserverStub);
      const { store } = createMockStore({});

      const { unmount } = render(DecisionsViewHarness, { props: { store } });
      const disconnect = vi.spyOn(IntersectionObserverStub.instances[0]!, 'disconnect');

      unmount();

      expect(disconnect).toHaveBeenCalledTimes(1);
    });
  });
});
