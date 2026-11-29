import { describe, expect, it } from 'vitest';
import { formatCost, formatTokens, formatUsage, usageTooltip } from './usage.js';

describe('formatCost', () => {
  it('keeps small amounts readable with enough decimals', () => {
    expect(formatCost(0.000042)).toBe('$0.000042');
    expect(formatCost(0.00001995)).toBe('$0.00001995');
    expect(formatCost(0.005)).toBe('$0.005');
    expect(formatCost(0.0123456789)).toBe('$0.0123');
    expect(formatCost(1.23456789)).toBe('$1.2346');
    expect(formatCost(12.5)).toBe('$12.5');
    expect(formatCost(0)).toBe('$0');
  });
});

describe('formatTokens', () => {
  it('reads the chat-completions names', () => {
    expect(
      formatTokens({ prompt_tokens: 12, completion_tokens: 3, total_tokens: 15, cost: 1 })
    ).toBe('12 in · 3 out');
  });

  it('reads the decisions (input/output) names', () => {
    expect(formatTokens({ input_tokens: 475, output_tokens: 74, cost: 0.00001995 })).toBe(
      '475 in · 74 out'
    );
  });

  it('shows a missing count as a dash when the other is there', () => {
    expect(formatTokens({ prompt_tokens: 7 })).toBe('7 in · — out');
  });

  it('returns null without any count', () => {
    expect(formatTokens({ cost: 1 })).toBeNull();
    expect(formatTokens(null)).toBeNull();
    expect(formatTokens('many')).toBeNull();
    expect(formatTokens([1, 2])).toBeNull();
    expect(formatTokens({ prompt_tokens: '12' })).toBeNull();
  });
});

describe('formatUsage', () => {
  it('joins tokens and cost, each only when reported', () => {
    expect(formatUsage({ prompt_tokens: 12, completion_tokens: 3 }, 0.000042)).toBe(
      '12 in · 3 out · $0.000042'
    );
    expect(formatUsage({ input_tokens: 475, output_tokens: 74 }, null)).toBe('475 in · 74 out');
    expect(formatUsage(null, 0.5)).toBe('$0.5');
  });

  it('returns null when the reply reported nothing', () => {
    expect(formatUsage(null, null)).toBeNull();
    expect(formatUsage({ cost: 0 }, null)).toBeNull();
  });
});

describe('usageTooltip', () => {
  it('is the usage as compact JSON, or undefined without one', () => {
    expect(usageTooltip({ input_tokens: 475, cost: 0.00001995 })).toBe(
      '{"input_tokens":475,"cost":0.00001995}'
    );
    expect(usageTooltip(null)).toBeUndefined();
    expect(usageTooltip(undefined)).toBeUndefined();
  });
});
