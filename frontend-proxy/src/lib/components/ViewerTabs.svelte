<script lang="ts">
  import { createEventDispatcher } from 'svelte';
  import type { ViewerView } from '../../stores/ProxyLogsStore.js';

  /**
   * The viewer's header tabs. Controlled: the parent owns the active view (the
   * store's `activeView`) and is told about clicks through `tabChange`.
   */
  interface Props {
    active?: ViewerView;
  }

  let { active = 'chats' }: Props = $props();

  const dispatch = createEventDispatcher<{
    tabChange: { view: ViewerView };
  }>();

  const tabs: { view: ViewerView; label: string; testId: string }[] = [
    { view: 'chats', label: 'Chats', testId: 'tab-chats' },
    { view: 'decisions', label: 'Decisions', testId: 'tab-decisions' }
  ];
</script>

<div class="viewer-tabs" role="tablist" aria-label="Viewer">
  {#each tabs as tab (tab.view)}
    <button
      class="tab-button"
      class:active={active === tab.view}
      role="tab"
      aria-selected={active === tab.view}
      data-testid={tab.testId}
      onclick={() => dispatch('tabChange', { view: tab.view })}
    >
      {tab.label}
    </button>
  {/each}
</div>

<style>
  .viewer-tabs {
    display: flex;
    gap: var(--spacing-xs);
  }

  .tab-button {
    padding: var(--spacing-sm) var(--spacing-md);
    border: none;
    border-bottom: 2px solid transparent;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: var(--font-size-sm);
    font-weight: 500;
    cursor: pointer;
    transition: all var(--transition-fast);
  }

  .tab-button:hover {
    color: var(--color-text);
    background: var(--color-bg-tertiary);
  }

  .tab-button.active {
    color: var(--color-primary);
    border-bottom-color: var(--color-primary);
  }
</style>
