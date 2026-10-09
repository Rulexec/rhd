<script lang="ts">
  import { tick } from 'svelte';
  import { flowResult } from 'mobx';
  import { getAppStore } from '../../context.js';
  import { mobxObservable } from '../../util/mobxObservable.svelte.js';
  import { COMMANDS_SCHEMA, type CommandEntry } from '../api/schemas.js';
  import { findActiveCommandToken, type ActiveCommandToken } from '../commands/token.js';
  import { filterCommands } from '../commands/filter.js';
  import { mergeCommandEntries } from '../commands/states.js';
  import CommandAutocomplete from './CommandAutocomplete.svelte';

  interface Props {
    onMessageSent?: () => void;
  }

  let { onMessageSent }: Props = $props();

  const appStore = getAppStore();
  const chatStore = appStore.chat;
  const pluginsStore = appStore.plugins;

  // Bridge MobX observables to Svelte reactivity.
  // mobxObservable returns a getter and must be invoked at component top level.
  const currentChatIdGetter = mobxObservable(() => chatStore.currentChatId);
  const isConnectedGetter = mobxObservable(() => appStore.connection.isConnected);
  const commandStatesGetter = mobxObservable(() =>
    pluginsStore.statesWithSchema(COMMANDS_SCHEMA)
  );

  let currentChatId = $derived(currentChatIdGetter());
  let isConnected = $derived(isConnectedGetter());
  let commandStates = $derived(commandStatesGetter());

  let inputValue: string = $state('');
  let textareaEl: HTMLTextAreaElement | null = $state(null);
  let isSending: boolean = $state(false);
  let errorMessage: string | null = $state(null);

  let canSend: boolean = $derived(
    inputValue.trim().length > 0 && currentChatId != null && isConnected && !isSending
  );

  // --- Command autocomplete -------------------------------------------------

  /** Merged, deduplicated command registry from every commands:1 state. */
  let commandEntries = $derived(mergeCommandEntries(commandStates));
  let commandNames = $derived(commandEntries.map(entry => entry.name));

  /** Caret as a UTF-16 index (the raw textarea selectionStart). */
  let caret = $state(0);

  /** Key of the dismissed token (Escape / Space / click-outside / accept). */
  let dismissedKey: string | null = $state(null);

  /** Highlighted row in the suggestion popup. */
  let selectedIndex = $state(0);

  let inputContainerEl: HTMLDivElement | null = $state(null);
  let popupEl: HTMLDivElement | null = $state(null);

  /**
   * UTF-16 index → code-point index (findActiveCommandToken's convention;
   * the two differ only with non-BMP characters before the token).
   */
  function utf16ToCodePointIndex(text: string, utf16Index: number): number {
    let codePoints = 0;
    let i = 0;
    while (i < utf16Index && i < text.length) {
      i += (text.codePointAt(i) ?? 0) > 0xffff ? 2 : 1;
      codePoints++;
    }
    return codePoints;
  }

  /** Identity of one token instance — a different token re-arms the popup. */
  function tokenKey(t: ActiveCommandToken): string {
    return `${t.start}:${t.end}:${t.query}`;
  }

  let token = $derived(
    findActiveCommandToken(inputValue, utf16ToCodePointIndex(inputValue, caret), commandNames)
  );
  let items: CommandEntry[] = $derived(
    token === null ? [] : filterCommands(commandEntries, token.query)
  );
  let open = $derived(token !== null && items.length > 0 && tokenKey(token) !== dismissedKey);

  // Reset the highlight whenever the filtered list changes (query or registry).
  $effect(() => {
    items;
    selectedIndex = 0;
  });

  function syncCaret(): void {
    if (textareaEl) caret = textareaEl.selectionStart ?? 0;
  }

  function dismissActiveToken(): void {
    if (token !== null) dismissedKey = tokenKey(token);
  }

  function moveSelection(delta: number): void {
    if (items.length === 0) return;
    selectedIndex = (selectedIndex + delta + items.length) % items.length;
  }

  /**
   * Accept a command: replace the whole token with the canonical `/name` (no
   * trailing space), place the caret right after it, and dismiss the
   * resulting token so the list does not instantly reopen.
   */
  async function acceptCommand(name: string): Promise<void> {
    if (token === null) return;
    const chars = Array.from(inputValue);
    const before = chars.slice(0, token.start).join('');
    const after = chars.slice(token.end).join('');
    const inserted = `/${name}`;
    const nextValue = before + inserted + after;
    // UTF-16 offset for the textarea selection API.
    const nextCaret = before.length + inserted.length;

    inputValue = nextValue;
    caret = nextCaret;
    errorMessage = null;

    const nextToken = findActiveCommandToken(
      nextValue,
      utf16ToCodePointIndex(nextValue, nextCaret),
      commandNames
    );
    if (nextToken !== null) dismissedKey = tokenKey(nextToken);

    // Selection and height need the bound value applied to the textarea first.
    await tick();
    if (textareaEl) {
      textareaEl.setSelectionRange(nextCaret, nextCaret);
      textareaEl.focus();
      autoResize();
    }
  }

  function handleWindowPointerDown(event: PointerEvent): void {
    if (!open) return;
    const target = event.target as Node | null;
    if (target === null) return;
    if (inputContainerEl?.contains(target)) return;
    if (popupEl?.contains(target)) return;
    dismissActiveToken();
  }

  // --------------------------------------------------------------------------

  /**
   * Auto-resize textarea based on content.
   */
  function autoResize(): void {
    if (!textareaEl) return;

    // Reset height to auto to get correct scrollHeight
    textareaEl.style.height = 'auto';

    // Set height to scrollHeight (max 200px)
    const newHeight = Math.min(textareaEl.scrollHeight, 200);
    textareaEl.style.height = `${newHeight}px`;
  }

  /**
   * Handle input event.
   */
  function handleInput(): void {
    syncCaret();
    autoResize();
    errorMessage = null;
  }

  /**
   * Handle keydown event.
   */
  function handleKeydown(event: KeyboardEvent): void {
    // Autocomplete keys take precedence while the suggestion list is open.
    if (open) {
      switch (event.key) {
        case 'ArrowDown':
          event.preventDefault();
          moveSelection(1);
          return;
        case 'ArrowUp':
          event.preventDefault();
          moveSelection(-1);
          return;
        case 'Tab': {
          event.preventDefault();
          const selected = items[selectedIndex] ?? items[0];
          if (selected) void acceptCommand(selected.name);
          return;
        }
        case 'Escape':
          event.preventDefault();
          dismissActiveToken();
          return;
        case ' ':
          // Dismiss without preventDefault — the space is typed normally.
          dismissActiveToken();
          return;
      }
    }

    // Enter without Shift sends message
    if (event.key === 'Enter' && !event.shiftKey) {
      event.preventDefault();
      void handleSend();
    }
    // Shift+Enter adds new line (default behavior)
  }

  /**
   * Send message to queue.
   */
  async function handleSend(): Promise<void> {
    if (!canSend || currentChatId == null) return;

    const content = inputValue.trim();
    if (!content) return;

    if (!isConnected) {
      errorMessage = 'Not connected to server';
      return;
    }

    isSending = true;
    errorMessage = null;

    try {
      await flowResult(chatStore.addQueueMessage(currentChatId, 'user', content));
      inputValue = '';
      caret = 0;
      dismissedKey = null;

      // Reset textarea height
      if (textareaEl) {
        textareaEl.style.height = 'auto';
      }

      onMessageSent?.();
    } catch (error) {
      // Provide more specific error messages
      const errorText = error instanceof Error ? error.message : String(error);
      if (errorText.includes('WebSocket not connected')) {
        errorMessage = 'Lost connection to server. Please reconnect.';
      } else if (errorText.includes('timeout')) {
        errorMessage = 'Request timed out. Please try again.';
      } else {
        errorMessage = errorText || 'Failed to send message';
      }
    } finally {
      isSending = false;
    }
  }
</script>

<svelte:window onpointerdown={handleWindowPointerDown} />

<div class="message-input">
  {#if errorMessage}
    <div class="input-error">
      <span class="text-error">{errorMessage}</span>
    </div>
  {/if}

  <div class="input-container" bind:this={inputContainerEl}>
    {#if open}
      <div class="autocomplete-popup" bind:this={popupEl}>
        <CommandAutocomplete
          items={items}
          selectedIndex={selectedIndex}
          onSelect={acceptCommand}
        />
      </div>
    {/if}

    <textarea
      bind:this={textareaEl}
      bind:value={inputValue}
      oninput={handleInput}
      onkeydown={handleKeydown}
      onkeyup={syncCaret}
      onclick={syncCaret}
      onblur={dismissActiveToken}
      placeholder="Type a message... (Enter to send, Shift+Enter for new line)"
      disabled={!isConnected || currentChatId == null}
      rows="1"
      class="input-textarea"
    ></textarea>

    <button
      class="send-button"
      class:active={canSend}
      disabled={!canSend}
      onclick={handleSend}
      title="Send message"
    >
      {isSending ? '⏳' : '📤'}
    </button>
  </div>

  {#if currentChatId == null}
    <div class="input-hint">
      <span class="text-muted">Select a chat to send messages</span>
    </div>
  {:else if !isConnected}
    <div class="input-hint">
      <span class="text-error">Not connected to server</span>
    </div>
  {/if}
</div>

<style>
  .message-input {
    padding: var(--spacing-md);
    border-top: 1px solid var(--color-border);
    background: var(--color-bg-secondary);
  }

  .input-error {
    padding: var(--spacing-xs) var(--spacing-sm);
    margin-bottom: var(--spacing-sm);
    background: var(--color-error-bg);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-sm);
  }

  .input-container {
    position: relative;
    display: flex;
    gap: var(--spacing-sm);
    align-items: flex-end;
  }

  .autocomplete-popup {
    position: absolute;
    bottom: 100%;
    left: 0;
    right: 0;
    margin-bottom: var(--spacing-xs);
    z-index: 100;
  }

  .input-textarea {
    flex: 1;
    padding: var(--spacing-sm) var(--spacing-md);
    border: 1px solid var(--color-border);
    border-radius: var(--radius-md);
    background: var(--color-bg);
    color: var(--color-text);
    font-size: var(--font-size-md);
    font-family: inherit;
    line-height: 1.5;
    resize: none;
    overflow: hidden;
    min-height: 40px;
    max-height: 200px;
  }

  .input-textarea:focus {
    outline: none;
    border-color: var(--color-primary);
  }

  .input-textarea:disabled {
    background: var(--color-bg-tertiary);
    cursor: not-allowed;
  }

  .send-button {
    padding: var(--spacing-sm) var(--spacing-md);
    border: none;
    border-radius: var(--radius-md);
    background: var(--color-bg-tertiary);
    color: var(--color-text-secondary);
    font-size: var(--font-size-lg);
    cursor: not-allowed;
    transition: all var(--transition-fast);
  }

  .send-button.active {
    background: var(--color-primary);
    color: white;
    cursor: pointer;
  }

  .send-button.active:hover {
    background: var(--color-primary-hover);
  }

  .send-button:disabled {
    opacity: 0.5;
  }

  .input-hint {
    margin-top: var(--spacing-xs);
    font-size: var(--font-size-xs);
  }

  .text-muted {
    color: var(--color-text-muted);
  }

  .text-error {
    color: var(--color-error);
  }
</style>
