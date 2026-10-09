<script lang="ts">
  import type { CommandEntry } from '../api/schemas.js';
  import commonStyles from '../styles/common.module.css';

  interface Props {
    items: CommandEntry[];
    selectedIndex: number;
    onSelect: (name: string) => void;
  }

  let { items, selectedIndex, onSelect }: Props = $props();

  let listEl: HTMLUListElement | null = $state(null);

  // Keep the highlighted row visible as the selection moves or the list
  // changes. scrollIntoView is not implemented in jsdom — the optional call
  // keeps component tests green.
  $effect(() => {
    selectedIndex;
    items;
    const row = listEl?.querySelectorAll('.command-item')[selectedIndex];
    row?.scrollIntoView?.({ block: 'nearest' });
  });
</script>

<ul class="command-autocomplete" bind:this={listEl}>
  {#each items as item, index (item.name)}
    <li>
      <!--
        preventDefault on pointerdown keeps focus in the textarea so the
        popup's blur-dismissal cannot close the list before the click lands.
      -->
      <button
        type="button"
        class="command-item"
        class:selected={index === selectedIndex}
        onpointerdown={(event) => event.preventDefault()}
        onclick={() => onSelect(item.name)}
      >
        <span class="command-name">/{item.name}</span>
        {#if item.description}
          <span class="command-description {commonStyles['text-muted']}">{item.description}</span>
        {/if}
      </button>
    </li>
  {/each}
</ul>

<style>
  .command-autocomplete {
    margin: 0;
    padding: var(--spacing-xs) 0;
    list-style: none;
    max-height: 240px;
    overflow-y: auto;
    background: var(--color-bg);
    border: 1px solid var(--color-border);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-lg);
  }

  .command-item {
    display: flex;
    align-items: baseline;
    gap: var(--spacing-sm);
    width: 100%;
    padding: var(--spacing-xs) var(--spacing-md);
    border: none;
    border-left: 3px solid transparent;
    background: transparent;
    text-align: left;
    font-size: var(--font-size-sm);
    cursor: pointer;
    transition: background var(--transition-fast);
  }

  .command-item:hover {
    background: var(--color-bg-secondary);
  }

  .command-item.selected {
    background: var(--color-bg-tertiary);
    border-left-color: var(--color-primary);
  }

  .command-name {
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    font-weight: 500;
    white-space: nowrap;
  }

  .command-description {
    font-size: var(--font-size-xs);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
