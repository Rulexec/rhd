import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, cleanup, fireEvent } from '@testing-library/svelte';
import CommandAutocomplete from './CommandAutocomplete.svelte';
import type { CommandEntry } from '../api/schemas.js';

const items: CommandEntry[] = [
  {
    name: 'example',
    description: 'Insert the example prompt',
    steps: [{ type: 'prompt', role: 'user' }]
  },
  {
    name: 'reset',
    steps: [{ type: 'prompt', role: 'user' }]
  },
  {
    name: 'tags',
    description: 'Tag the chat',
    steps: [{ type: 'chat_tags', add: [], remove: [] }]
  }
];

function selectedRow(container: HTMLElement): Element | null {
  return container.querySelector('.command-item.selected');
}

afterEach(cleanup);

describe('CommandAutocomplete', () => {
  it('renders each command as /name with its muted description', () => {
    const { getByText } = render(CommandAutocomplete, {
      props: { items, selectedIndex: 0, onSelect: vi.fn() }
    });

    expect(getByText('/example')).toBeTruthy();
    expect(getByText('Insert the example prompt')).toBeTruthy();
    expect(getByText('/tags')).toBeTruthy();
    expect(getByText('Tag the chat')).toBeTruthy();
  });

  it('renders the name only when the command has no description', () => {
    const { getByText } = render(CommandAutocomplete, {
      props: { items, selectedIndex: 0, onSelect: vi.fn() }
    });

    const row = getByText('/reset').closest('.command-item');
    expect(row).toBeTruthy();
    expect(row!.querySelector('.command-description')).toBeNull();
  });

  it('highlights the first item initially', () => {
    const { container } = render(CommandAutocomplete, {
      props: { items, selectedIndex: 0, onSelect: vi.fn() }
    });

    expect(container.querySelectorAll('.command-item').length).toBe(3);
    expect(selectedRow(container)?.textContent).toContain('/example');
  });

  it('moves the highlight when selectedIndex changes', async () => {
    const onSelect = vi.fn();
    const { rerender, container } = render(CommandAutocomplete, {
      props: { items, selectedIndex: 0, onSelect }
    });

    await rerender({ items, selectedIndex: 2, onSelect });

    expect(selectedRow(container)?.textContent).toContain('/tags');
  });

  it('emits onSelect with the command name when a row is clicked', async () => {
    const onSelect = vi.fn();
    const { getByText } = render(CommandAutocomplete, {
      props: { items, selectedIndex: 0, onSelect }
    });

    await fireEvent.click(getByText('/tags'));

    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect).toHaveBeenCalledWith('tags');
  });
});
