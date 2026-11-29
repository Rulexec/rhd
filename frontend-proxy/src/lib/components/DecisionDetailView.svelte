<script lang="ts">
  import type { DecisionDetail } from '../../lib/api/schemas.js';
  import { formatUsage } from '../../util/usage.js';
  import RawBodyView from './RawBodyView.svelte';
  import commonStyles from '../styles/common.module.css';

  interface Props {
    decisionDetail: DecisionDetail;
    onClose: () => void;
  }

  let { decisionDetail, onClose }: Props = $props();

  // What the reply said about itself, shown only when it reported it.
  let servedBy = $derived(decisionDetail.summary.responseModel);
  let usageText = $derived(formatUsage(decisionDetail.summary.usage, decisionDetail.summary.cost));
</script>

<div class="decision-detail" data-testid="decision-detail">
  <div class="decision-detail-header">
    <span class="decision-detail-title">
      Request #{decisionDetail.summary.id}
      <span class="decision-detail-meta {commonStyles['text-muted']}">
        {decisionDetail.summary.ts} · {decisionDetail.summary.path}
        {#if decisionDetail.summary.model} · {decisionDetail.summary.model}{/if}
        · {decisionDetail.summary.status ?? 'in flight'}
        {#if decisionDetail.summary.provider} · {decisionDetail.summary.provider}{/if}
        {#if decisionDetail.summary.error}
          · <span class={commonStyles['text-error']}>{decisionDetail.summary.error}</span>
        {/if}
        {#if servedBy !== null}
          · served by <span class="served-model">{servedBy}</span>
        {/if}
        {#if usageText !== null}
          · <span data-testid="decision-usage">{usageText}</span>
        {/if}
      </span>
    </span>
    <button
      class="{commonStyles['btn']} {commonStyles['btn-ghost']} {commonStyles['btn-sm']}"
      onclick={onClose}
      data-testid="decision-detail-close"
    >
      × Close
    </button>
  </div>

  <div class="decision-detail-bodies">
    <RawBodyView body={decisionDetail.requestBody} label="Request Body — exactly as received" />
    <RawBodyView
      body={decisionDetail.responseBody}
      label="Response Body — the JSON reply exactly as sent"
    />
  </div>
</div>

<style>
  .decision-detail {
    display: flex;
    flex-direction: column;
    gap: var(--spacing-sm);
    padding: var(--spacing-md);
    border: 1px solid var(--color-border);
    border-radius: var(--radius-md);
    background: var(--color-bg);
  }

  .decision-detail-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--spacing-md);
  }

  .decision-detail-title {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--spacing-sm);
    font-weight: 600;
  }

  .decision-detail-meta {
    font-size: var(--font-size-xs);
    font-weight: 400;
  }

  .served-model {
    color: var(--color-text);
    font-weight: 600;
  }

  .decision-detail-bodies {
    display: flex;
    flex-direction: column;
    gap: var(--spacing-md);
    min-width: 0;
  }
</style>
