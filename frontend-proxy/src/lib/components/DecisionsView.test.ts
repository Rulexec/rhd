import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, cleanup, fireEvent } from '@testing-library/svelte';
import DecisionsViewHarness from './DecisionsViewHarness.svelte';
import type { ProxyLogsStore } from '../../stores/ProxyLogsStore.js';
import type { DecisionDetail, DecisionSummary } from '../api/schemas.js';

const QUESTIONS = { refund: { type: 'noul', instructions: 'Is a refund being asked for?' } };
const ANSWERS = { refund: { type: 'noul', noul: 0.8 } };
const EMPTY_TEXT =
  "No logged decisions yet — send a request to the proxy's Decisions endpoint and press Refresh";

const decision = (id: number, overrides: Partial<DecisionSummary> = {}): DecisionSummary => ({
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
  questions: QUESTIONS,
  answers: ANSWERS,
  responseModel: null,
  usage: null,
  cost: null,
  ...overrides
});

const detail = (id: number, overrides: Partial<DecisionDetail> = {}): DecisionDetail => ({
  summary: decision(id),
  requestBody: '{"model":"any","state":"charged twice"}',
  responseBody: '{"id":"dec-1-0","answers":{"refund":{"noul":0.8}}}',
  ...overrides
});

/**
 * Build a mocked ProxyLogsStore for DecisionsView component tests.
 * `mobxObservable`'s autorun runs once against plain fields, which is enough
 * for static render assertions. openDecision must return a promise — the
 * component calls flowResult(...).catch on it.
 * The lazy-loading footer is covered by DecisionsViewLoadMore.test.ts; here
 * the list is always fully loaded (no footer).
 */
function createMockStore(options: {
  decisions?: DecisionSummary[];
  loading?: boolean;
  error?: string | null;
  selectedDecisionId?: number | null;
  decisionDetail?: DecisionDetail | null;
}) {
  const openDecision = vi.fn().mockResolvedValue(undefined);
  const closeDecision = vi.fn();
  const mockStore = {
    _decisions: options.decisions ?? [],
    decisionsLoading: options.loading ?? false,
    decisionsError: options.error ?? null,
    selectedDecisionId: options.selectedDecisionId ?? null,
    decisionDetail: options.decisionDetail ?? null,
    get decisions() {
      return [...this._decisions];
    },
    get hasDecisions() {
      return this._decisions.length > 0;
    },
    get hasMoreDecisions() {
      return false;
    },
    get decisionsLoadingMore() {
      return false;
    },
    get decisionsLoadMoreError() {
      return null;
    },
    get decisionsTotal() {
      return null;
    },
    openDecision,
    closeDecision
  };
  return { store: mockStore as unknown as ProxyLogsStore, openDecision, closeDecision };
}

afterEach(() => {
  cleanup();
});

describe('DecisionsView', () => {
  describe('status states', () => {
    it('should show the empty hint and no table when nothing is logged', () => {
      const { store } = createMockStore({ decisions: [] });

      const { getByText, queryByRole } = render(DecisionsViewHarness, { props: { store } });

      expect(getByText(EMPTY_TEXT)).toBeTruthy();
      expect(queryByRole('table')).toBeNull();
    });

    it('should show the loading state and hide the table while loading', () => {
      const { store } = createMockStore({ decisions: [decision(1)], loading: true });

      const { getByText, queryByRole } = render(DecisionsViewHarness, { props: { store } });

      expect(getByText('Loading decisions...')).toBeTruthy();
      expect(queryByRole('table')).toBeNull();
    });

    it('should show the error text and hide the table on failure', () => {
      const { store } = createMockStore({ decisions: [decision(1)], error: 'decisions boom' });

      const { getByText, queryByRole } = render(DecisionsViewHarness, { props: { store } });

      expect(getByText('decisions boom')).toBeTruthy();
      expect(queryByRole('table')).toBeNull();
    });
  });

  describe('table', () => {
    it('should render the five columns and one row per request', () => {
      const { store } = createMockStore({ decisions: [decision(1), decision(2)] });

      const { getAllByRole, getAllByTestId } = render(DecisionsViewHarness, { props: { store } });

      expect(getAllByRole('columnheader').map((th) => th.textContent)).toEqual([
        'Request',
        'Status',
        'State',
        'Questions',
        'Results'
      ]);
      expect(getAllByTestId('decision-row')).toHaveLength(2);
    });

    it('should show id, time, path and model in Request and code, provider, attempts and duration in Status', () => {
      const { store } = createMockStore({
        decisions: [
          decision(7, {
            ts: '2026-11-27T10:30:00Z',
            path: '/v1/decisions',
            model: 'model-b',
            provider: 'beta',
            attempts: 2,
            durationMs: 1234
          })
        ]
      });

      const { getByTestId, container } = render(DecisionsViewHarness, { props: { store } });
      const row = getByTestId('decision-row');
      const cells = row.querySelectorAll('td');

      expect(cells[0]!.textContent).toContain('#7');
      expect(cells[0]!.textContent).toContain('/v1/decisions');
      expect(cells[0]!.textContent).toContain('model-b');
      expect(cells[0]!.textContent).toContain(new Date('2026-11-27T10:30:00Z').toLocaleTimeString());
      expect(cells[1]!.textContent).toContain('200');
      expect(cells[1]!.textContent).toContain('beta');
      expect(cells[1]!.textContent).toContain('2 attempts');
      expect(cells[1]!.textContent).toContain('1234ms');
      // Success is not painted as a failure.
      expect(container.querySelector('.st-ok')?.textContent).toBe('200');
      expect(container.querySelector('.st-error')).toBeNull();
    });

    it('should name the model that served an any request, and show the price it reported', () => {
      const { store } = createMockStore({
        decisions: [
          decision(1, {
            responseModel: 'typesafe/jev-1.14',
            usage: { input_tokens: 475, output_tokens: 74, cost: 0.00001995 },
            cost: 0.00001995
          }),
          // Nothing reported (a request logged before schema v4): no arrow, no price.
          decision(2),
          // The reply names the requested model itself: nothing to point out.
          decision(3, { model: 'model-a', responseModel: 'model-a', cost: 0.5 })
        ]
      });

      const { getAllByTestId, getAllByText } = render(DecisionsViewHarness, { props: { store } });

      // The alias asked stays visible; the answering model is named under it.
      expect(getAllByText('any')).toHaveLength(2);
      const models = getAllByTestId('decision-model');
      expect(models).toHaveLength(1);
      expect(models[0]!.textContent).toContain('→ typesafe/jev-1.14');

      const costs = getAllByTestId('decision-cost');
      expect(costs).toHaveLength(2);
      expect(costs[0]!.textContent).toContain('475 in · 74 out · $0.00001995');
      expect(costs[1]!.textContent).toContain('$0.5');
    });

    it('should render a string state as plain text and object values as pretty JSON', () => {
      const { store } = createMockStore({ decisions: [decision(1)] });

      const { getByTestId } = render(DecisionsViewHarness, { props: { store } });
      const cells = getByTestId('decision-row').querySelectorAll('td');

      // State: the string itself, in a plain span inside a height-capped
      // container — the same collapse as the JSON cells — and no <pre>.
      expect(cells[2]!.querySelector('pre')).toBeNull();
      expect(cells[2]!.querySelector('.plain')?.textContent).toBe('charged twice');
      expect(cells[2]!.querySelector('.cell-value .plain')).not.toBeNull();
      // Questions and Results: pretty JSON.
      const pres = getByTestId('decision-row').querySelectorAll('pre.json');
      expect(pres).toHaveLength(2);
      expect(pres[0]!.textContent).toBe(JSON.stringify(QUESTIONS, null, 2));
      expect(pres[1]!.textContent).toBe(JSON.stringify(ANSWERS, null, 2));
      expect(cells[3]!.textContent).toContain('"instructions": "Is a refund being asked for?"');
    });

    it('should render an array state with media parts as pretty JSON', () => {
      const state = ['Photo:', { type: 'image_url', image_url: { url: 'data:image/jpeg;base64,AAAA' } }];
      const { store } = createMockStore({ decisions: [decision(1, { state })] });

      const { getByTestId } = render(DecisionsViewHarness, { props: { store } });
      const cells = getByTestId('decision-row').querySelectorAll('td');

      expect(cells[2]!.querySelector('pre.json')?.textContent).toBe(JSON.stringify(state, null, 2));
    });

    it('should show a dash for a null state and null answers', () => {
      const { store } = createMockStore({
        decisions: [decision(1, { state: null, questions: null, answers: null })]
      });

      const { getByTestId } = render(DecisionsViewHarness, { props: { store } });
      const cells = getByTestId('decision-row').querySelectorAll('td');

      expect(cells[2]!.textContent).toBe('—');
      expect(cells[3]!.textContent).toBe('—');
      expect(cells[4]!.textContent).toBe('—');
      expect(getByTestId('decision-row').querySelectorAll('pre')).toHaveLength(0);
    });

    it('should render an in-flight request with an hourglass and dashes', () => {
      const { store } = createMockStore({
        decisions: [
          decision(1, { status: null, provider: null, attempts: null, durationMs: null })
        ]
      });

      const { getByTestId, getByText } = render(DecisionsViewHarness, { props: { store } });
      const cells = getByTestId('decision-row').querySelectorAll('td');

      expect(getByText('⏳')).toBeTruthy();
      expect(cells[1]!.textContent).toContain('no provider');
      expect(cells[1]!.textContent).toContain('—');
      expect(getByTestId('decision-row').getAttribute('aria-expanded')).toBe('false');
    });

    it('should render a failed request with its status in red and the error in Results', () => {
      const { store } = createMockStore({
        decisions: [
          decision(1, {
            status: 503,
            error: 'upstream unavailable',
            provider: null,
            attempts: 2,
            answers: null
          })
        ]
      });

      const { getByTestId, getByText } = render(DecisionsViewHarness, { props: { store } });
      const cells = getByTestId('decision-row').querySelectorAll('td');

      const status = getByText('503');
      expect(status.className).toContain('st-error');
      expect(getByText('upstream unavailable').className).toContain('text-error');
      expect(cells[4]!.textContent).toBe('upstream unavailable');
    });
  });

  describe('row interaction', () => {
    it('should call openDecision with the row id on a row click', async () => {
      const { store, openDecision, closeDecision } = createMockStore({
        decisions: [decision(1), decision(2)]
      });

      const { getAllByTestId } = render(DecisionsViewHarness, { props: { store } });

      await fireEvent.click(getAllByTestId('decision-row')[1]!);

      expect(openDecision).toHaveBeenCalledTimes(1);
      expect(openDecision).toHaveBeenCalledWith(2);
      expect(closeDecision).not.toHaveBeenCalled();
    });

    it('should call closeDecision when the already selected row is clicked again', async () => {
      const { store, openDecision, closeDecision } = createMockStore({
        decisions: [decision(1), decision(2)],
        selectedDecisionId: 1
      });

      const { getAllByTestId } = render(DecisionsViewHarness, { props: { store } });

      await fireEvent.click(getAllByTestId('decision-row')[0]!);

      expect(closeDecision).toHaveBeenCalledTimes(1);
      expect(openDecision).not.toHaveBeenCalled();
    });

    it('should open another row instead of closing when a different row is clicked', async () => {
      const { store, openDecision, closeDecision } = createMockStore({
        decisions: [decision(1), decision(2)],
        selectedDecisionId: 1
      });

      const { getAllByTestId } = render(DecisionsViewHarness, { props: { store } });

      await fireEvent.click(getAllByTestId('decision-row')[1]!);

      expect(openDecision).toHaveBeenCalledWith(2);
      expect(closeDecision).not.toHaveBeenCalled();
    });

    it('should toggle with Enter and Space, and ignore other keys', async () => {
      const { store, openDecision } = createMockStore({ decisions: [decision(1)] });

      const { getByTestId } = render(DecisionsViewHarness, { props: { store } });
      const row = getByTestId('decision-row');

      await fireEvent.keyDown(row, { key: 'a' });
      expect(openDecision).not.toHaveBeenCalled();
      await fireEvent.keyDown(row, { key: 'Enter' });
      await fireEvent.keyDown(row, { key: ' ' });
      expect(openDecision).toHaveBeenCalledTimes(2);
      expect(row.tabIndex).toBe(0);
    });

    it('should highlight the selected row while its detail is still loading', () => {
      const { store } = createMockStore({ decisions: [decision(1)], selectedDecisionId: 1 });

      const { getByTestId, queryByTestId } = render(DecisionsViewHarness, { props: { store } });
      const row = getByTestId('decision-row');

      expect(row.className).toContain('selected');
      expect(row.getAttribute('aria-expanded')).toBe('false');
      expect(queryByTestId('decision-detail-row')).toBeNull();
    });
  });

  describe('detail', () => {
    it('should show both raw bodies right below the expanded row and mark it expanded', async () => {
      const { store } = createMockStore({
        decisions: [decision(1), decision(2)],
        selectedDecisionId: 2,
        decisionDetail: detail(2, { responseBody: null })
      });

      const { getAllByTestId, getByTestId, container } = render(DecisionsViewHarness, {
        props: { store }
      });
      const rows = getAllByTestId('decision-row');
      expect(rows[0]!.getAttribute('aria-expanded')).toBe('false');
      expect(rows[1]!.getAttribute('aria-expanded')).toBe('true');

      // Exactly one detail, and it is the table row right after the open one.
      const detailRow = getByTestId('decision-detail-row');
      expect(rows[1]!.nextElementSibling).toBe(detailRow);
      expect(rows[0]!.nextElementSibling).toBe(rows[1]);
      expect(detailRow.querySelector('[data-testid="decision-detail"]')).toBeTruthy();

      // Request body pretty-printed; the in-flight response has the placeholder.
      expect(container.querySelectorAll('.raw-body-pre')).toHaveLength(1);
      expect(container.querySelector('.raw-body-pre')?.textContent).toBe(
        JSON.stringify({ model: 'any', state: 'charged twice' }, null, 2)
      );
      expect(getByTestId('decision-detail').textContent).toContain('— nothing recorded —');
    });

    it('should call closeDecision when the detail is closed', async () => {
      const { store, closeDecision } = createMockStore({
        decisions: [decision(1)],
        selectedDecisionId: 1,
        decisionDetail: detail(1)
      });

      const { getByTestId } = render(DecisionsViewHarness, { props: { store } });

      await fireEvent.click(getByTestId('decision-detail-close'));

      expect(closeDecision).toHaveBeenCalledTimes(1);
    });
  });
});
