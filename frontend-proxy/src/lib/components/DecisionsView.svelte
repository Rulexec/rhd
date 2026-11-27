<script lang="ts">
  import { flowResult } from 'mobx';
  import { getProxyLogsStore } from '../../context.js';
  import type { DecisionSummary } from '../../lib/api/schemas.js';
  import { mobxObservable } from '../../util/mobxObservable.svelte.js';
  import StatusMessage from './StatusMessage.svelte';
  import DecisionDetailView from './DecisionDetailView.svelte';
  import commonStyles from '../styles/common.module.css';

  const store = getProxyLogsStore();

  // Bridge MobX observables to Svelte reactivity (top-level calls required).
  const decisionsGetter = mobxObservable(() => store.decisions);
  const hasDecisionsGetter = mobxObservable(() => store.hasDecisions);
  const loadingGetter = mobxObservable(() => store.decisionsLoading);
  const errorGetter = mobxObservable(() => store.decisionsError);
  const selectedDecisionIdGetter = mobxObservable(() => store.selectedDecisionId);
  const detailGetter = mobxObservable(() => store.decisionDetail);

  let decisions = $derived(decisionsGetter());
  let hasDecisions = $derived(hasDecisionsGetter());
  let loading = $derived(loadingGetter());
  let error = $derived(errorGetter());
  let selectedDecisionId = $derived(selectedDecisionIdGetter());
  let detail = $derived(detailGetter());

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
    <span class="plain">{value}</span>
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
    <div class="decisions-scroll">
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

  .json {
    margin: 0;
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    line-height: 1.45;
    white-space: pre-wrap;
    word-break: break-word;
    max-height: 160px;
    overflow: auto;
  }
</style>
