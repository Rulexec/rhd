/**
 * Formatting of what a reply reported about its cost and token usage. The
 * numbers come from the upstream (`usage` in the logging database, schema v4)
 * and are shown as reported — a cost is never computed or estimated here.
 *
 * Field names differ by API: chat completions use `prompt_tokens` /
 * `completion_tokens`, OpenRouter's Decisions replies `input_tokens` /
 * `output_tokens`. Both are read.
 */

/** A non-array object. */
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** The first of `names` that holds a finite number in `usage`; null when none does. */
function numberField(usage: Record<string, unknown>, ...names: string[]): number | null {
  for (const name of names) {
    const value = usage[name];
    if (typeof value === 'number' && Number.isFinite(value)) {
      return value;
    }
  }
  return null;
}

/**
 * A price in USD style, with as many decimals as the amount needs to stay
 * readable: 8 below $0.0001, 6 below $0.01, 4 above, trailing zeros dropped.
 */
export function formatCost(cost: number): string {
  const decimals = cost < 0.0001 ? 8 : cost < 0.01 ? 6 : 4;
  const fixed = cost.toFixed(decimals).replace(/(\.\d*?)0+$/, '$1').replace(/\.$/, '');
  return `$${fixed}`;
}

/** `"<input> in · <output> out"`; null when the usage has neither count. */
export function formatTokens(usage: unknown): string | null {
  if (!isRecord(usage)) {
    return null;
  }
  const input = numberField(usage, 'prompt_tokens', 'input_tokens');
  const output = numberField(usage, 'completion_tokens', 'output_tokens');
  if (input === null && output === null) {
    return null;
  }
  return `${input ?? '—'} in · ${output ?? '—'} out`;
}

/**
 * One line for a request: its token counts and its cost, joined with ` · `,
 * each part only when reported. Null when the reply reported neither.
 */
export function formatUsage(usage: unknown, cost: number | null): string | null {
  const parts = [formatTokens(usage), cost === null ? null : formatCost(cost)].filter(
    (part): part is string => part !== null
  );
  return parts.length > 0 ? parts.join(' · ') : null;
}

/** The usage as compact JSON, for a tooltip; undefined without one. */
export function usageTooltip(usage: unknown): string | undefined {
  return usage === null || usage === undefined ? undefined : JSON.stringify(usage);
}
