import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, cleanup, fireEvent } from '@testing-library/svelte';
import ViewerTabsHarness from './ViewerTabsHarness.svelte';

afterEach(() => {
  cleanup();
});

describe('ViewerTabs', () => {
  it('should render a Chats tab and a Decisions tab', () => {
    const { getByTestId, getAllByRole } = render(ViewerTabsHarness, {
      props: { active: 'chats' }
    });

    expect(getAllByRole('tab')).toHaveLength(2);
    expect(getByTestId('tab-chats').textContent).toBe('Chats');
    expect(getByTestId('tab-decisions').textContent).toBe('Decisions');
  });

  it('should mark the active tab as selected and the other one not', () => {
    const { getByTestId, unmount } = render(ViewerTabsHarness, {
      props: { active: 'chats' }
    });
    expect(getByTestId('tab-chats').getAttribute('aria-selected')).toBe('true');
    expect(getByTestId('tab-decisions').getAttribute('aria-selected')).toBe('false');
    expect(getByTestId('tab-chats').className).toContain('active');
    unmount();

    const decisions = render(ViewerTabsHarness, { props: { active: 'decisions' } });
    expect(decisions.getByTestId('tab-decisions').getAttribute('aria-selected')).toBe('true');
    expect(decisions.getByTestId('tab-chats').getAttribute('aria-selected')).toBe('false');
    expect(decisions.getByTestId('tab-decisions').className).toContain('active');
  });

  it('should default to Chats and be controlled: a click never selects by itself', async () => {
    const { getByTestId } = render(ViewerTabsHarness, { props: {} });
    expect(getByTestId('tab-chats').getAttribute('aria-selected')).toBe('true');

    await fireEvent.click(getByTestId('tab-decisions'));

    // The parent owns the active view; until it changes the prop, Chats stays.
    expect(getByTestId('tab-chats').getAttribute('aria-selected')).toBe('true');
    expect(getByTestId('tab-decisions').getAttribute('aria-selected')).toBe('false');
  });

  it('should dispatch tabChange with the clicked view', async () => {
    const onTabChange = vi.fn();

    const { getByTestId } = render(ViewerTabsHarness, {
      props: { active: 'chats', onTabChange }
    });

    await fireEvent.click(getByTestId('tab-decisions'));
    expect(onTabChange).toHaveBeenCalledTimes(1);
    expect(onTabChange).toHaveBeenCalledWith({ view: 'decisions' });

    await fireEvent.click(getByTestId('tab-chats'));
    expect(onTabChange).toHaveBeenCalledTimes(2);
    expect(onTabChange).toHaveBeenLastCalledWith({ view: 'chats' });
  });
});
