<script lang="ts">
  import { flowResult } from 'mobx';
  import { getAppStore } from '../../context.js';
  import { mobxObservable } from '../../util/mobxObservable.svelte.js';
  import { flattenChatTree } from '../chatTree.js';
  import ChatListItem from './ChatListItem.svelte';
  import ConfirmModal from './ConfirmModal.svelte';
  import commonStyles from '../styles/common.module.css';

  import { createEventDispatcher } from 'svelte';

  interface Props {
    selectedChatId?: number | null;
  }

  let { selectedChatId = null }: Props = $props();

  const dispatch = createEventDispatcher<{
    chatSelect: { chatId: number };
  }>();

  const appStore = getAppStore();
  const chatsListStore = appStore.chatsList;

  // Bridge MobX observables to Svelte reactivity.
  // mobxObservable returns a getter and must be invoked at component top level.
  const hasChatsGetter = mobxObservable(() => chatsListStore.hasChats);
  const chatsLoadingGetter = mobxObservable(() => chatsListStore.loading);
  const chatsErrorGetter = mobxObservable(() => chatsListStore.error);
  const isConnectedGetter = mobxObservable(() => appStore.connection.isConnected);
  const chatTreeGetter = mobxObservable(() => chatsListStore.chatTree);
  const autoExpandGetter = mobxObservable(() => chatsListStore.autoExpandIds);

  let hasChats = $derived(hasChatsGetter());
  let chatsLoading = $derived(chatsLoadingGetter());
  let chatsError = $derived(chatsErrorGetter());
  let isConnected = $derived(isConnectedGetter());
  let chatTree = $derived(chatTreeGetter());
  let autoExpandIds = $derived(autoExpandGetter());

  // Session-only expansion state (D4): all roots collapsed on load. The store's
  // autoExpandIds grows when a sub-chat is spawned live; the latest manual
  // action on a root wins (D5) — manualExpanded/manualCollapsed are updated
  // exclusively in handleToggle.
  let manualExpanded = $state(new Set<number>());
  let manualCollapsed = $state(new Set<number>());

  let effectiveExpanded = $derived(
    new Set([...manualExpanded, ...autoExpandIds].filter(id => !manualCollapsed.has(id)))
  );

  let rows = $derived(flattenChatTree(chatTree, effectiveExpanded));

  let showDeleteAllModal: boolean = $state(false);
  let isCreating: boolean = $state(false);
  let isDeleting: boolean = $state(false);

  function isExpanded(chatId: number): boolean {
    return effectiveExpanded.has(chatId);
  }

  function handleToggle(chatId: number): void {
    const expanded = effectiveExpanded.has(chatId);
    manualCollapsed = new Set(
      expanded ? [...manualCollapsed, chatId] : [...manualCollapsed].filter(id => id !== chatId)
    );
    manualExpanded = new Set(
      expanded ? [...manualExpanded].filter(id => id !== chatId) : [...manualExpanded, chatId]
    );
  }

  async function handleCreateChat() {
    if (!isConnected) {
      return;
    }

    isCreating = true;
    try {
      const chatId = await flowResult(chatsListStore.createNewChat());
      if (chatId !== null) {
        dispatch('chatSelect', { chatId });
      }
    } catch (error) {
      console.error('Failed to create chat:', error);
    } finally {
      isCreating = false;
    }
  }

  function handleDeleteAllClick() {
    showDeleteAllModal = true;
  }

  async function handleDeleteAllConfirm() {
    showDeleteAllModal = false;
    isDeleting = true;
    try {
      const success = await chatsListStore.deleteAllChats();
      if (!success) {
        console.error('Failed to delete all chats');
      }
    } catch (error) {
      console.error('Failed to delete all chats:', error);
    } finally {
      isDeleting = false;
    }
  }

  function handleDeleteAllCancel() {
    showDeleteAllModal = false;
  }

  function handleChatClick(chatId: number) {
    dispatch('chatSelect', { chatId });
  }
</script>

<div class="chat-list">
  <div class="chat-list-header">
    <button
      class="{commonStyles['btn']} {commonStyles['btn-primary']} {commonStyles['btn-sm']}"
      disabled={isCreating || !isConnected}
      onclick={handleCreateChat}
    >
      {isCreating ? 'Creating...' : '+ New Chat'}
    </button>
  </div>

  {#if chatsLoading}
    <div class="chat-list-loading">
      <span class="text-muted">Loading chats...</span>
    </div>
  {:else if chatsError}
    <div class="chat-list-error">
      <span class="text-error">{chatsError}</span>
      <button class="btn-icon" onclick={() => chatsListStore.error = null} title="Dismiss">×</button>
    </div>
  {:else if !hasChats}
    <div class="chat-list-empty">
      <span class="text-muted">No chats yet</span>
    </div>
  {:else}
    <ul class="{commonStyles['list']} chat-list-items">
      {#each rows as row (row.chat.id)}
        <ChatListItem
          {row}
          selected={selectedChatId === row.chat.id}
          expanded={isExpanded(row.chat.id)}
          onChatClick={handleChatClick}
          onToggle={handleToggle}
        />
      {/each}
    </ul>
  {/if}

  {#if hasChats}
    <div class="chat-list-footer">
      <button
        class="{commonStyles['btn']} {commonStyles['btn-danger']} {commonStyles['btn-sm']}"
        disabled={isDeleting}
        onclick={handleDeleteAllClick}
      >
        {isDeleting ? 'Deleting...' : 'Delete All Chats'}
      </button>
    </div>
  {/if}
</div>

{#if showDeleteAllModal}
  <ConfirmModal
    title="Delete All Chats"
    message="Are you sure you want to delete all chats? This action cannot be undone."
    confirmText="Delete All"
    confirmVariant="danger"
    onConfirm={handleDeleteAllConfirm}
    onCancel={handleDeleteAllCancel}
  />
{/if}

<style>
  .chat-list {
    display: flex;
    flex-direction: column;
    height: 100%;
    border-right: 1px solid var(--color-border);
    background: var(--color-bg-secondary);
  }

  .chat-list-header {
    padding: var(--spacing-md);
    border-bottom: 1px solid var(--color-border);
  }

  .chat-list-loading,
  .chat-list-empty {
    padding: var(--spacing-lg);
    text-align: center;
  }

  .chat-list-error {
    padding: var(--spacing-sm) var(--spacing-md);
    background: var(--color-error-bg);
    border-bottom: 1px solid var(--color-error);
    display: flex;
    align-items: center;
    justify-content: space-between;
    font-size: var(--font-size-sm);
  }

  .btn-icon {
    background: none;
    border: none;
    color: var(--color-error);
    font-size: var(--font-size-lg);
    cursor: pointer;
    padding: 0;
    width: 20px;
    height: 20px;
    display: flex;
    align-items: center;
    justify-content: center;
    border-radius: var(--radius-sm);
    transition: background var(--transition-fast);
  }

  .btn-icon:hover {
    background: rgba(0, 0, 0, 0.1);
  }

  .chat-list-items {
    flex: 1;
    overflow-y: auto;
  }

  .chat-list-footer {
    padding: var(--spacing-md);
    border-top: 1px solid var(--color-border);
  }
</style>
