import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, cleanup, fireEvent } from '@testing-library/svelte';
import RequestDetailView from './RequestDetailView.svelte';
import type { RequestDetail } from '../api/schemas.js';

const detail: RequestDetail = {
  summary: {
    id: 42,
    chatId: 1,
    ts: '2026-09-27T10:00:00Z',
    method: 'POST',
    path: '/v1/chat/completions',
    model: 'z-ai/glm-5.3',
    stream: true,
    status: 200,
    durationMs: 1234,
    error: null,
    hasAssembled: true,
    responseModel: null,
    usage: null,
    cost: null
  },
  requestBody: '{"model":"z-ai/glm-5.3","messages":[]}',
  responseBody: 'data: {"delta":"hi"}\n\ndata: [DONE]\n',
  responseAssembled: '{"role":"assistant","content":"hello"}',
  responseMeta: null,
  responseBodyPruned: false
};

afterEach(() => {
  cleanup();
});

describe('RequestDetailView', () => {
  it('should render request metadata (id, method, path, status, duration)', () => {
    const { getByTestId, queryByTestId } = render(RequestDetailView, {
      props: { requestDetail: detail, onClose: vi.fn() }
    });

    const text = getByTestId('request-detail').textContent ?? '';
    expect(text).toContain('Request #42');
    expect(text).toContain('SSE');
    expect(text).toContain('POST /v1/chat/completions');
    expect(text).toContain('200');
    expect(text).toContain('1234ms');
    // Nothing reported (nulls): no serving model and no usage line.
    expect(queryByTestId('request-usage')).toBeNull();
  });

  it('should name the model that served the request and its usage, when reported', () => {
    const served: RequestDetail = {
      ...detail,
      summary: {
        ...detail.summary,
        responseModel: 'z-ai/glm-5.3-20260927',
        usage: { prompt_tokens: 12, completion_tokens: 3, total_tokens: 15, cost: 0.000042 },
        cost: 0.000042
      }
    };

    const { getByTestId } = render(RequestDetailView, {
      props: { requestDetail: served, onClose: vi.fn() }
    });

    const usage = getByTestId('request-usage').textContent ?? '';
    expect(usage).toContain('served by z-ai/glm-5.3-20260927');
    expect(usage).toContain('12 in · 3 out · $0.000042');
  });

  it('should show a reported cost without token counts as the price alone', () => {
    const costOnly: RequestDetail = {
      ...detail,
      summary: { ...detail.summary, usage: { cost: 0.5 }, cost: 0.5 }
    };

    const { getByTestId } = render(RequestDetailView, {
      props: { requestDetail: costOnly, onClose: vi.fn() }
    });

    expect(getByTestId('request-usage').textContent?.trim()).toBe('$0.5');
  });

  it('should show the pretty-printed request body on the default tab', () => {
    const { container, getByRole } = render(RequestDetailView, {
      props: { requestDetail: detail, onClose: vi.fn() }
    });

    expect(getByRole('tab', { selected: true }).textContent).toBe('Raw Request');
    const pre = container.querySelector('.raw-body-pre');
    expect(pre?.textContent).toBe(
      JSON.stringify({ model: 'z-ai/glm-5.3', messages: [] }, null, 2)
    );
  });

  it('should switch to the response body and assembled reply tabs', async () => {
    const { container, getByText } = render(RequestDetailView, {
      props: { requestDetail: detail, onClose: vi.fn() }
    });

    await fireEvent.click(getByText('Raw Response'));
    expect(container.querySelector('.raw-body-pre')?.textContent).toBe(
      'data: {"delta":"hi"}\n\ndata: [DONE]\n'
    );

    await fireEvent.click(getByText('Assembled Reply'));
    expect(container.querySelector('.raw-body-pre')?.textContent).toBe(
      JSON.stringify({ role: 'assistant', content: 'hello' }, null, 2)
    );
  });

  it('should show the empty placeholder when responseBody is null (in flight)', async () => {
    const inFlight: RequestDetail = {
      ...detail,
      responseBody: null,
      responseBodyPruned: false,
      summary: { ...detail.summary, status: null, durationMs: null, stream: false }
    };

    const { getByText } = render(RequestDetailView, {
      props: { requestDetail: inFlight, onClose: vi.fn() }
    });

    await fireEvent.click(getByText('Raw Response'));

    expect(getByText('— nothing recorded —')).toBeTruthy();
  });

  it('should show pruned SSE notice and metadata tab with preserved fields', async () => {
    const pruned: RequestDetail = {
      ...detail,
      summary: {
        ...detail.summary,
        responseModel: 'glm-5.4',
        usage: {
          prompt_tokens: 7466,
          completion_tokens: 66,
          total_tokens: 7532,
          prompt_tokens_details: { cached_tokens: 7424 }
        }
      },
      responseBody: null,
      responseBodyPruned: true,
      responseMeta: { id: 'gen-1', provider: 'CoreWeave', choice: { finish_reason: 'stop' } }
    };

    const { container, getByText } = render(RequestDetailView, {
      props: { requestDetail: pruned, onClose: vi.fn() }
    });

    await fireEvent.click(getByText('Raw Response'));
    expect(getByText('— SSE stream pruned (older than 24h) —')).toBeTruthy();

    await fireEvent.click(getByText('Metadata'));
    const pre = container.querySelector('.raw-body-pre')?.textContent ?? '';
    expect(pre).toContain('"cached_tokens": 7424');
    expect(pre).toContain('"provider": "CoreWeave"');
    expect(pre).toContain('"responseModel": "glm-5.4"');
  });

  it('should call onClose when the close button is clicked', async () => {
    const onClose = vi.fn();

    const { getByTestId } = render(RequestDetailView, {
      props: { requestDetail: detail, onClose }
    });

    await fireEvent.click(getByTestId('request-detail-close'));

    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
