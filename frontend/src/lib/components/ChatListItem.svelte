<script lang="ts">
  import commonStyles from '../styles/common.module.css';
  import { displayTags, type ChatTreeRow } from '../chatTree.js';

  /**
   * A single flattened row of the hierarchical chats list. Handles chevron
   * expansion for parents, depth indentation, the collapsed child-count
   * badge, and hides structural sub-chat tags from the tag chips.
   */
  interface Props {
    row: ChatTreeRow;
    selected: boolean;
    expanded: boolean;
    onChatClick: (chatId: number) => void;
    onToggle: (chatId: number) => void;
  }

  let { row, selected, expanded, onChatClick, onToggle }: Props = $props();

  let tags = $derived(displayTags(row.chat.tags));

  function handleToggleClick(event: MouseEvent | KeyboardEvent): void {
    event.stopPropagation();
    onToggle(row.chat.id);
  }

  function formatTime(dateString: string): string {
    const date = new Date(dateString);
    const now = new Date();
    const diffMs = now.getTime() - date.getTime();
    const diffMins = Math.floor(diffMs / 60000);
    const diffHours = Math.floor(diffMs / 3600000);
    const diffDays = Math.floor(diffMs / 86400000);

    if (diffMins < 1) return 'just now';
    if (diffMins < 60) return `${diffMins}m ago`;
    if (diffHours < 24) return `${diffHours}h ago`;
    if (diffDays < 7) return `${diffDays}d ago`;
    return date.toLocaleDateString();
  }
</script>

<li
  class="{commonStyles['list-item']} {selected ? commonStyles['active'] : ''}"
  onclick={() => onChatClick(row.chat.id)}
  onkeydown={(e) => e.key === 'Enter' && onChatClick(row.chat.id)}
  role="button"
  tabindex="0"
  aria-selected={selected}
>
  <div class="chat-item-content" style="margin-left: calc(var(--chat-indent) * {row.depth})">
    <div class="chat-item-title-row">
      {#if row.childCount > 0}
        <button
          class="chevron"
          class:chevron-expanded={expanded}
          onclick={handleToggleClick}
          onkeydown={(e) => e.key === 'Enter' && handleToggleClick(e)}
          aria-expanded={expanded}
          aria-label={expanded ? 'Collapse sub-chats' : 'Expand sub-chats'}
          title="{row.childCount} sub-chat{row.childCount === 1 ? '' : 's'}"
        >▶</button>
      {:else}
        <span class="chevron-spacer" aria-hidden="true"></span>
      {/if}
      <div class="chat-item-title truncate">{row.chat.title}</div>
      {#if row.childCount > 0 && !expanded}
        <span class="child-count text-muted">{row.childCount}</span>
      {/if}
    </div>
    <div class="chat-item-meta">
      <span class="text-muted text-sm">{formatTime(row.chat.updatedAt)}</span>
      {#if tags.length > 0}
        <div class="chat-item-tags">
          {#each tags.slice(0, 2) as tag}
            <span class={commonStyles['tag']}>{tag}</span>
          {/each}
          {#if tags.length > 2}
            <span class="text-muted text-sm">+{tags.length - 2}</span>
          {/if}
        </div>
      {/if}
    </div>
  </div>
</li>

<style>
  .chat-item-content {
    --chat-indent: 14px;

    display: flex;
    flex-direction: column;
    gap: var(--spacing-xs);
  }

  .chat-item-title-row {
    display: flex;
    align-items: center;
    gap: var(--spacing-xs);
    min-width: 0;
  }

  .chevron,
  .chevron-spacer {
    flex: none;
    width: 16px;
    height: 16px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font-size: 9px;
  }

  .chevron {
    background: none;
    border: none;
    padding: 0;
    color: var(--color-text-muted, inherit);
    cursor: pointer;
    transition: transform var(--transition-fast);
  }

  .chevron:hover {
    color: var(--color-text);
  }

  .chevron-expanded {
    transform: rotate(90deg);
  }

  .child-count {
    flex: none;
    font-size: var(--font-size-xs);
  }

  .chat-item-title {
    font-weight: 500;
    font-size: var(--font-size-sm);
    min-width: 0;
  }

  .chat-item-meta {
    display: flex;
    align-items: center;
    gap: var(--spacing-sm);
    padding-left: 16px; /* align with the title, past the chevron */
  }

  .chat-item-tags {
    display: flex;
    gap: var(--spacing-xs);
    align-items: center;
  }

  .text-sm {
    font-size: var(--font-size-xs);
  }

  @media (max-width: 480px) {
    .chat-item-content {
      --chat-indent: 10px;
    }
  }
</style>
