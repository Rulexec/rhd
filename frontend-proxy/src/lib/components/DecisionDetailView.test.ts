import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, cleanup, fireEvent } from '@testing-library/svelte';
import DecisionDetailViewHarness from './DecisionDetailViewHarness.svelte';
import type { DecisionDetail } from '../api/schemas.js';

const detail: DecisionDetail = {
  summary: {
    id: 42,
    ts: '2026-11-27T10:00:00Z',
    path: '/decisions',
    model: 'any',
    status: 200,
    durationMs: 1234,
    error: null,
    provider: 'alpha',
    attempts: 1,
    state: 'charged twice',
    questions: { refund: { type: 'noul' } },
    answers: { refund: { type: 'noul', noul: 0.8 } }
  },
  requestBody: '{"model":"any","state":"charged twice","questions":{"refund":{"type":"noul"}}}',
  responseBody: '{"id":"dec-1-0","provider":"alpha","answers":{"refund":{"noul":0.8}}}'
};

afterEach(() => {
  cleanup();
});

describe('DecisionDetailView', () => {
  it('should render the request id, path, model, status and provider', () => {
    const { getByTestId } = render(DecisionDetailViewHarness, {
      props: { decisionDetail: detail, onClose: vi.fn() }
    });

    const text = getByTestId('decision-detail').textContent ?? '';
    expect(text).toContain('Request #42');
    expect(text).toContain('/decisions');
    expect(text).toContain('any');
    expect(text).toContain('200');
    expect(text).toContain('alpha');
  });

  it('should show both the request body and the response body, pretty-printed', () => {
    const { container, getByText } = render(DecisionDetailViewHarness, {
      props: { decisionDetail: detail, onClose: vi.fn() }
    });

    // Both bodies are shown at once: no tabs to switch.
    expect(getByText(/Request Body/)).toBeTruthy();
    expect(getByText(/Response Body/)).toBeTruthy();
    const pres = container.querySelectorAll('.raw-body-pre');
    expect(pres).toHaveLength(2);
    expect(pres[0]!.textContent).toBe(
      JSON.stringify(JSON.parse(detail.requestBody), null, 2)
    );
    expect(pres[1]!.textContent).toBe(
      JSON.stringify(JSON.parse(detail.responseBody!), null, 2)
    );
  });

  it('should show the empty placeholder for a null response body (in flight)', () => {
    const { container, getByText } = render(DecisionDetailViewHarness, {
      props: { decisionDetail: { ...detail, responseBody: null }, onClose: vi.fn() }
    });

    expect(container.querySelectorAll('.raw-body-pre')).toHaveLength(1);
    expect(getByText('— nothing recorded —')).toBeTruthy();
  });

  it('should show the error text of a failed request', () => {
    const failed: DecisionDetail = {
      summary: { ...detail.summary, status: 503, provider: null, attempts: 2, error: 'upstream unavailable' },
      requestBody: detail.requestBody,
      responseBody: '{"error":{"code":503,"message":"upstream unavailable"}}'
    };

    const { getByTestId, getByText } = render(DecisionDetailViewHarness, {
      props: { decisionDetail: failed, onClose: vi.fn() }
    });

    expect(getByTestId('decision-detail').textContent).toContain('503');
    // The meta line names the error in red (the CSS-module class is hashed in
    // tests, so match on the class name fragment, not a CSS selector).
    expect(getByText('upstream unavailable').className).toContain('text-error');
  });

  it('should call onClose when the close button is clicked', async () => {
    const onClose = vi.fn();

    const { getByTestId } = render(DecisionDetailViewHarness, {
      props: { decisionDetail: detail, onClose }
    });

    await fireEvent.click(getByTestId('decision-detail-close'));

    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
