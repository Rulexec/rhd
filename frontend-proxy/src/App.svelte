<script lang="ts">
  import { onMount } from 'svelte';
  import { defaultProxyLogsApi } from './lib/api/ProxyLogsApi.js';
  import { ProxyLogsStore } from './stores/ProxyLogsStore.js';
  import type { ViewerView } from './stores/ProxyLogsStore.js';
  import { setProxyLogsStore } from './context.js';
  import { mobxObservable } from './util/mobxObservable.svelte.js';
  import ChatsList from './lib/components/ChatsList.svelte';
  import ChatDetailView from './lib/components/ChatDetailView.svelte';
  import DecisionsView from './lib/components/DecisionsView.svelte';
  import RefreshButton from './lib/components/RefreshButton.svelte';
  import ViewerTabs from './lib/components/ViewerTabs.svelte';
  import commonStyles from './lib/styles/common.module.css';

  const store = new ProxyLogsStore({ api: defaultProxyLogsApi });
  setProxyLogsStore(store);

  // Bridge MobX observables to Svelte reactivity (top-level calls required).
  const activeViewGetter = mobxObservable(() => store.activeView);
  let activeView = $derived(activeViewGetter());

  let selectedChatId: number | null = $state(null);

  onMount(() => {
    void store.loadChats();
  });

  async function handleChatSelect(event: CustomEvent<{ chatId: number }>) {
    selectedChatId = event.detail.chatId;
    await store.openChat(event.detail.chatId);
  }

  function handleTabChange(event: CustomEvent<{ view: ViewerView }>) {
    store.setView(event.detail.view);
  }
</script>

<div class="app">
  <header class="app-header">
    <h1>RHD Proxy Logs</h1>
    <ViewerTabs active={activeView} on:tabChange={handleTabChange} />
    <RefreshButton />
  </header>

  <main class="app-main">
    {#if activeView === 'decisions'}
      <!-- The chats layout is only unmounted: its selection lives in the
           store, so switching back restores it. -->
      <DecisionsView />
    {:else}
      <div class="viewer-layout">
        <aside class="viewer-sidebar">
          <ChatsList {selectedChatId} on:chatSelect={handleChatSelect} />
        </aside>
        <section class="viewer-content">
          {#if selectedChatId === null}
            <div class="viewer-placeholder">
              <span class={commonStyles['text-muted']}>
                Select a chat to inspect its conversation and raw logs.
              </span>
            </div>
          {:else}
            <ChatDetailView />
          {/if}
        </section>
      </div>
    {/if}
  </main>
</div>

<style>
  .app {
    display: flex;
    flex-direction: column;
    height: 100vh;
    background: var(--color-bg);
    color: var(--color-text);
  }

  .app-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--spacing-md);
    padding-bottom: 0;
    border-bottom: 1px solid var(--color-border);
    background: var(--color-bg-secondary);
  }

  .app-header h1 {
    margin: 0;
    font-size: var(--font-size-lg);
  }

  .app-main {
    flex: 1;
    overflow: hidden;
  }

  .viewer-layout {
    display: flex;
    height: 100%;
  }

  .viewer-sidebar {
    width: 300px;
    flex-shrink: 0;
  }

  .viewer-content {
    flex: 1;
    overflow: hidden;
  }

  .viewer-placeholder {
    display: flex;
    align-items: center;
    justify-content: center;
    height: 100%;
  }
</style>
