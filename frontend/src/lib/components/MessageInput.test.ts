import { describe, it, expect, vi, afterEach, beforeAll } from 'vitest';
import { render, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import MessageInputHarness from './MessageInputHarness.svelte';
import { COMMANDS_SCHEMA, type PluginState } from '../api/schemas.js';
import { ensureParserLoaded } from '../commands/token.js';
import type { AppStore } from '../../stores/AppStore.js';

// MessageInput's deriveds call the wasm-backed token parser on render;
// load the committed artifact once before the suite (jsdom cannot fetch it).
beforeAll(async () => {
  await ensureParserLoaded();
});

/**
 * Fabricated commands:1 state content, deliberately unsorted to prove the
 * merged registry is sorted by name (example, reset, tags).
 */
function commandsState(): PluginState {
  return {
    pluginId: 'commands',
    key: 'commands',
    content: JSON.stringify({
      commands: [
        {
          name: 'tags',
          description: 'Tag the chat',
          steps: [{ type: 'chat_tags', add: [], remove: [] }]
        },
        {
          name: 'example',
          description: 'Insert the example prompt',
          steps: [{ type: 'prompt', role: 'user' }]
        },
        {
          name: 'reset',
          steps: [{ type: 'prompt', role: 'user' }]
        }
      ]
    }),
    format: 'json',
    schema: COMMANDS_SCHEMA,
    version: 1,
    updatedAt: '2026-10-10 00:00:00'
  };
}

function createFixture() {
  const addQueueMessage = vi.fn().mockResolvedValue(undefined);
  const appStore = {
    chat: {
      currentChatId: 1,
      addQueueMessage
    },
    connection: { isConnected: true },
    plugins: {
      statesWithSchema: vi.fn().mockReturnValue([commandsState()])
    }
  } as unknown as AppStore;

  const rendered = render(MessageInputHarness, { props: { appStore } });
  const textarea = rendered.container.querySelector(
    'textarea.input-textarea'
  ) as HTMLTextAreaElement;

  return { addQueueMessage, textarea, ...rendered };
}

/** Replace the whole input value and put the caret at its end. */
async function type(textarea: HTMLTextAreaElement, value: string): Promise<void> {
  await fireEvent.input(textarea, {
    target: { value, selectionStart: value.length, selectionEnd: value.length }
  });
  await tick();
}

/** Press and release a key; returns false when the handler prevented default. */
async function press(textarea: HTMLTextAreaElement, key: string): Promise<boolean> {
  const notPrevented = await fireEvent.keyDown(textarea, { key });
  await tick();
  return notPrevented;
}

function popup(container: HTMLElement): Element | null {
  return container.querySelector('.autocomplete-popup');
}

function rowNames(container: HTMLElement): (string | null)[] {
  return [...container.querySelectorAll('.command-name')].map(el => el.textContent);
}

function selectedName(container: HTMLElement): string | null {
  return container.querySelector('.command-item.selected .command-name')?.textContent ?? null;
}

afterEach(cleanup);

describe('MessageInput command autocomplete', () => {
  it('opens the full sorted list when typing /', async () => {
    const { container, textarea } = createFixture();

    await type(textarea, '/');

    expect(popup(container)).toBeTruthy();
    expect(rowNames(container)).toEqual(['/example', '/reset', '/tags']);
    expect(selectedName(container)).toBe('/example');
  });

  it('filters case-insensitively: /exmple → example', async () => {
    const { container, textarea } = createFixture();

    await type(textarea, '/exmple');

    expect(popup(container)).toBeTruthy();
    expect(rowNames(container)).toEqual(['/example']);
  });

  it('suggests after a known command chain', async () => {
    const { container, textarea } = createFixture();

    await type(textarea, '/example /ex');

    expect(popup(container)).toBeTruthy();
    expect(rowNames(container)).toEqual(['/example']);
  });

  it('never opens in dead positions', async () => {
    const { container, textarea } = createFixture();

    await type(textarea, 'hello /ex');
    expect(popup(container)).toBeNull();

    await type(textarea, '/unk /ex');
    expect(popup(container)).toBeNull();
  });

  it('moves the highlight with wrap-around on ArrowUp/ArrowDown', async () => {
    const { container, textarea } = createFixture();

    await type(textarea, '/');
    expect(selectedName(container)).toBe('/example');

    await press(textarea, 'ArrowDown');
    expect(selectedName(container)).toBe('/reset');

    await press(textarea, 'ArrowUp');
    expect(selectedName(container)).toBe('/example');

    await press(textarea, 'ArrowUp');
    expect(selectedName(container)).toBe('/tags');

    await press(textarea, 'ArrowDown');
    expect(selectedName(container)).toBe('/example');
  });

  it('resets the highlight to the first item when the query changes', async () => {
    const { container, textarea } = createFixture();

    await type(textarea, '/');
    await press(textarea, 'ArrowUp'); // last item highlighted
    expect(selectedName(container)).toBe('/tags');

    await type(textarea, '/e');
    expect(selectedName(container)).toBe('/example');
  });

  it('Tab replaces the token with the canonical name and closes the list', async () => {
    const { container, textarea } = createFixture();

    await type(textarea, '/exmple');
    const notPrevented = await press(textarea, 'Tab');
    expect(notPrevented).toBe(false);

    await waitFor(() => expect(textarea.value).toBe('/example'));
    // No trailing space; caret sits right after the inserted name.
    expect(textarea.selectionStart).toBe('/example'.length);
    expect(textarea.selectionEnd).toBe('/example'.length);
    expect(popup(container)).toBeNull();
  });

  it('Space dismisses the list without preventing the keypress', async () => {
    const { container, textarea } = createFixture();

    await type(textarea, '/');
    const notPrevented = await press(textarea, ' ');
    expect(notPrevented).toBe(true);
    expect(popup(container)).toBeNull();

    // The typed space lands and the list stays gone.
    await type(textarea, '/ ');
    expect(popup(container)).toBeNull();
  });

  it('Escape closes the list and prevents default', async () => {
    const { container, textarea } = createFixture();

    await type(textarea, '/');
    const notPrevented = await press(textarea, 'Escape');
    expect(notPrevented).toBe(false);
    expect(popup(container)).toBeNull();
  });

  it('re-arms for a different token but keeps a re-typed dismissed token closed', async () => {
    const { container, textarea } = createFixture();

    await type(textarea, '/ex');
    await press(textarea, 'Escape');
    expect(popup(container)).toBeNull();

    // A different token re-arms the list.
    await type(textarea, '/e');
    expect(popup(container)).toBeTruthy();

    // Back to the exact dismissed token — still the one dismissed.
    await type(textarea, '/ex');
    expect(popup(container)).toBeNull();
  });

  it('Enter sends the message, clears the input and closes the list', async () => {
    const { addQueueMessage, container, textarea } = createFixture();

    await type(textarea, '/example');
    expect(popup(container)).toBeTruthy();

    const notPrevented = await press(textarea, 'Enter');
    expect(notPrevented).toBe(false);

    await waitFor(() =>
      expect(addQueueMessage).toHaveBeenCalledWith(1, 'user', '/example')
    );
    await waitFor(() => expect(textarea.value).toBe(''));
    expect(popup(container)).toBeNull();
  });

  it('closes the list when clicking outside', async () => {
    const { container, textarea } = createFixture();

    await type(textarea, '/');
    expect(popup(container)).toBeTruthy();

    await fireEvent.pointerDown(document.body);
    await tick();
    expect(popup(container)).toBeNull();
  });

  it('closes the list when the textarea loses focus', async () => {
    const { container, textarea } = createFixture();

    await type(textarea, '/');
    expect(popup(container)).toBeTruthy();

    await fireEvent.blur(textarea);
    await tick();
    expect(popup(container)).toBeNull();
  });

  it('inserts a clicked suggestion', async () => {
    const { container, getByText, textarea } = createFixture();

    await type(textarea, '/');
    await fireEvent.click(getByText('/tags'));

    await waitFor(() => expect(textarea.value).toBe('/tags'));
    expect(textarea.selectionStart).toBe('/tags'.length);
    expect(popup(container)).toBeNull();
  });
});
