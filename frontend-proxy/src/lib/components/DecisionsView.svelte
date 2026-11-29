<script lang="ts">
  import { flowResult } from 'mobx';
  import { getProxyLogsStore } from '../../context.js';
  import type { DecisionSummary } from '../../lib/api/schemas.js';
  import { mobxObservable } from '../../util/mobxObservable.svelte.js';
  import { formatUsage } from '../../util/usage.js';
  import StatusMessage from './StatusMessage.svelte';
  import DecisionDetailView from './DecisionDetailView.svelte';
  import commonStyles from '../styles/common.module.css';

  const store = getProxyLogsStore();

  // Bridge MobX observables to Svelte reactivity (top-level calls required).
  const decisionsGetter = mobxObservable(() => store.decisions);
  const hasDecisionsGetter = mobxObservable(() => store.hasDecisions);
  const loadingGetter = mobxObservable(() => store.decisionsLoading);
  const errorGetter = mobxObservable(() => store.decisionsError);
  const hasMoreGetter = mobxObservable(() => store.hasMoreDecisions);
  const loadingMoreGetter = mobxObservable(() => store.decisionsLoadingMore);
  const loadMoreErrorGetter = mobxObservable(() => store.decisionsLoadMoreError);
  const totalGetter = mobxObservable(() => store.decisionsTotal);
  const selectedDecisionIdGetter = mobxObservable(() => store.selectedDecisionId);
  const detailGetter = mobxObservable(() => store.decisionDetail);

  let decisions = $derived(decisionsGetter());
  let hasDecisions = $derived(hasDecisionsGetter());
  let loading = $derived(loadingGetter());
  let error = $derived(errorGetter());
  let hasMore = $derived(hasMoreGetter());
  let loadingMore = $derived(loadingMoreGetter());
  let loadMoreError = $derived(loadMoreErrorGetter());
  let total = $derived(totalGetter());
  let selectedDecisionId = $derived(selectedDecisionIdGetter());
  let detail = $derived(detailGetter());

  // The list is loaded lazily: older rows are fetched when the footer of the
  // table comes near the viewport (the "Load more" button does the same).
  let scrollContainer: HTMLDivElement | null = $state(null);
  let moreCell: HTMLTableCellElement | null = $state(null);
  let moreVisible: boolean = $state(false);

  $effect(() => {
    if (scrollContainer === null || moreCell === null || typeof IntersectionObserver === 'undefined') {
      return;
    }
    const observer = new IntersectionObserver(
      (entries) => {
        moreVisible = entries.some((entry) => entry.isIntersecting);
      },
      { root: scrollContainer, rootMargin: '0px 0px 200px 0px' }
    );
    observer.observe(moreCell);
    return () => observer.disconnect();
  });

  // Re-evaluated whenever a page landed: a footer still in view loads on.
  $effect(() => {
    if (moreVisible && hasMore && !loadingMore && !loadMoreError) {
      handleLoadMore();
    }
  });

  function handleLoadMore(): void {
    // Fire-and-forget: load errors land in store.decisionsLoadMoreError.
    void flowResult(store.loadMoreDecisions()).catch(() => {});
  }

  function formatClock(ts: string): string {
    return new Date(ts).toLocaleTimeString();
  }

  /** A `2xx` is a success; anything else (4xx, 5xx) is shown as failed. */
  function isFailed(decision: DecisionSummary): boolean {
    return decision.status !== null && decision.status >= 400;
  }

  function formatAttempts(attempts: number | null): string {
    if (attempts === null) return '—';
    return attempts === 1 ? '1 attempt' : `${attempts} attempts`;
  }

  /**
   * The model that actually served an `any` request — the answering
   * provider's model, which the reply names. Null when the reply names no
   * other model than the requested one.
   */
  function actualModel(decision: DecisionSummary): string | null {
    const { model, responseModel } = decision;
    return responseModel !== null && responseModel !== model ? responseModel : null;
  }

  /**
   * A row click toggles its detail: the open row closes, any other row opens.
   */
  function toggle(decision: DecisionSummary): void {
    if (store.selectedDecisionId === decision.id) {
      store.closeDecision();
      return;
    }
    // Fire-and-forget: load errors land in store.decisionsError.
    void flowResult(store.openDecision(decision.id)).catch(() => {});
  }

  /** Enter and Space toggle like a click; the Space scroll is suppressed. */
  function handleRowKeydown(event: KeyboardEvent, decision: DecisionSummary): void {
    if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      toggle(decision);
    }
  }

  function handleClose(): void {
    store.closeDecision();
  }
</script>

{#snippet jsonCell(value: unknown)}
  {#if typeof value === 'string'}
    <div class="cell-value">
      <span class="plain">{value}</span>
    </div>
  {:else if value === null || value === undefined}
    <span class="plain {commonStyles['text-muted']}">—</span>
  {:else}
    <pre class="json">{JSON.stringify(value, null, 2)}</pre>
  {/if}
{/snippet}

<div class="decisions-view">
  <StatusMessage
    {loading}
    {error}
    empty={!hasDecisions}
    loadingText="Loading decisions..."
    emptyText="No logged decisions yet — send a request to the proxy's Decisions endpoint and press Refresh"
  />

  {#if !loading && !error && hasDecisions}
    <div class="decisions-scroll" bind:this={scrollContainer}>
      <table class="decisions-table">
        <thead>
          <tr>
            <th class="col-request">Request</th>
            <th class="col-status">Status</th>
            <th class="col-json">State</th>
            <th class="col-json">Questions</th>
            <th class="col-json">Results</th>
          </tr>
        </thead>
        <tbody>
          {#each decisions as decision (decision.id)}
            {@const expanded = detail !== null && detail.summary.id === decision.id}
            {@const selected = selectedDecisionId === decision.id}
            <tr
              class="decision-row"
              class:selected
              onclick={() => toggle(decision)}
              onkeydown={(e) => handleRowKeydown(e, decision)}
              tabindex="0"
              aria-expanded={expanded}
              data-testid="decision-row"
            >
              <td class="col-request">
                <div class="request-id">#{decision.id}</div>
                <div class="request-meta {commonStyles['text-muted']}">{formatClock(decision.ts)}</div>
                <div class="request-meta {commonStyles['text-muted']}">{decision.path}</div>
                <div class="request-model">{decision.model ?? '—'}</div>
                {#if actualModel(decision) !== null}
                  <div
                    class="request-model {commonStyles['text-muted']}"
                    title="the model that served the request"
                    data-testid="decision-model"
                  >
                    → {actualModel(decision)}
                  </div>
                {/if}
              </td>
              <td class="col-status">
                <div class="status {isFailed(decision) ? 'st-error' : 'st-ok'}">
                  {decision.status ?? '⏳'}
                </div>
                <div class="request-meta {commonStyles['text-muted']}">
                  {decision.provider ?? 'no provider'}
                </div>
                <div class="request-meta {commonStyles['text-muted']}">
                  {formatAttempts(decision.attempts)}
                </div>
                <div class="request-meta {commonStyles['text-muted']}">
                  {decision.durationMs === null ? '—' : `${decision.durationMs}ms`}
                </div>
                <!-- The price and token counts the reply reported; nothing without a reply. -->
                {#if decision.cost !== null || decision.usage !== null}
                  <div class="request-meta" data-testid="decision-cost">
                    {formatUsage(decision.usage, decision.cost)}
                  </div>
                {/if}
              </td>
              <td class="col-json">{@render jsonCell(decision.state)}</td>
              <td class="col-json">{@render jsonCell(decision.questions)}</td>
              <td class="col-json">
                {#if decision.error}
                  <span class="plain {commonStyles['text-error']}">{decision.error}</span>
                {:else}
                  {@render jsonCell(decision.answers)}
                {/if}
              </td>
            </tr>
            {#if expanded}
              <tr class="decision-detail-row" data-testid="decision-detail-row">
                <td colspan="5">
                  <DecisionDetailView decisionDetail={detail} onClose={handleClose} />
                </td>
              </tr>
            {/if}
          {/each}
          {#if loadingMore}
            <tr class="decisions-more-row">
              <td colspan="5" data-testid="decisions-more-loading">
                <div class="decisions-more">
                  <span class={commonStyles['text-muted']}>Loading more...</span>
                </div>
              </td>
            </tr>
          {:else if loadMoreError}
            <tr class="decisions-more-row">
              <td colspan="5" data-testid="decisions-more-error">
                <div class="decisions-more">
                  <span class={commonStyles['text-error']}>
                    Failed to load more: {loadMoreError}
                  </span>
                  <button
                    class="{commonStyles['btn']} {commonStyles['btn-ghost']} {commonStyles['btn-sm']}"
                    onclick={handleLoadMore}
                    data-testid="decisions-retry"
                  >
                    Retry
                  </button>
                </div>
              </td>
            </tr>
          {:else if hasMore}
            <tr class="decisions-more-row">
              <td colspan="5" bind:this={moreCell} data-testid="decisions-more">
                <div class="decisions-more">
                  <button
                    class="{commonStyles['btn']} {commonStyles['btn-ghost']} {commonStyles['btn-sm']}"
                    onclick={handleLoadMore}
                    data-testid="decisions-load-more"
                  >
                    Load more
                  </button>
                  <span class={commonStyles['text-muted']}>
                    {#if total !== null}{decisions.length} of {total} requests shown{:else}More requests available{/if}
                  </span>
                </div>
              </td>
            </tr>
          {/if}
        </tbody>
      </table>
    </div>
  {/if}
</div>

<style>
  .decisions-view {
    display: flex;
    flex-direction: column;
    height: 100%;
  }

  .decisions-scroll {
    flex: 1;
    min-height: 0;
    overflow: auto;
  }

  .decisions-table {
    width: 100%;
    table-layout: fixed;
    border-collapse: collapse;
    font-size: var(--font-size-xs);
  }

  th {
    position: sticky;
    top: 0;
    z-index: 1;
    padding: var(--spacing-sm) var(--spacing-md);
    background: var(--color-bg-secondary);
    border-bottom: 1px solid var(--color-border);
    text-align: left;
    font-weight: 500;
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }

  td {
    padding: var(--spacing-sm) var(--spacing-md);
    border-bottom: 1px solid var(--color-border);
    vertical-align: top;
  }

  .col-request {
    width: 17%;
  }

  .col-status {
    width: 17%;
  }

  .col-json {
    width: 22%;
  }

  .decision-row {
    cursor: pointer;
  }

  .decision-row:hover {
    background: var(--color-bg-secondary);
  }

  .decision-row:focus-visible {
    outline: 2px solid var(--color-primary);
    outline-offset: -2px;
  }

  .decision-row.selected {
    background: var(--color-bg-tertiary);
  }

  .decision-detail-row td {
    background: var(--color-bg-secondary);
  }

  .decisions-more-row td {
    padding: var(--spacing-md);
    text-align: center;
    border-bottom: none;
  }

  .decisions-more {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: center;
    gap: var(--spacing-md);
    word-break: break-word;
  }

  .request-id {
    font-weight: 600;
  }

  .request-meta {
    line-height: 1.5;
  }

  .request-model {
    color: var(--color-text-secondary);
    word-break: break-word;
  }

  .status {
    font-weight: 600;
    font-size: var(--font-size-md);
  }

  .st-ok {
    color: var(--color-success);
  }

  .st-error {
    color: var(--color-error);
  }

  .plain {
    white-space: pre-wrap;
    word-break: break-word;
  }

  /* Height-capped, scrollable value containers — the same for every column. */
  .cell-value,
  .json {
    max-height: 160px;
    overflow: auto;
  }

  .cell-value {
    padding: 2px 0;
  }

  .json {
    margin: 0;
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    line-height: 1.45;
    white-space: pre-wrap;
    word-break: break-word;
  }
</style>
