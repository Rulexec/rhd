import { describe, it, expect } from 'vitest';
import { filterCommands } from './filter.js';
import type { CommandEntry } from '../api/schemas.js';

/**
 * Unit tests for the command autocomplete filter.
 *
 * Coverage references (plans/commands-autocomplete-plan.md, Step 5):
 * - empty query returns all commands
 * - case-insensitive subsequence matching (`/exmple` -> `example`)
 * - ranking exact > prefix > subsequence, stable within ranks
 */

function entry(name: string): CommandEntry {
  return { name, steps: [{ type: 'prompt', role: 'user' }] };
}

function names(entries: CommandEntry[]): string[] {
  return entries.map(e => e.name);
}

describe('filterCommands', () => {
  it('should return all commands for an empty query in input order', () => {
    const entries = [entry('zeta'), entry('alpha'), entry('mid')];

    expect(names(filterCommands(entries, ''))).toEqual(['zeta', 'alpha', 'mid']);
  });

  it('should match case-insensitively as a subsequence', () => {
    const entries = [entry('example'), entry('exit')];

    // `/exmple` — the skipped `a` makes it a subsequence, not a prefix.
    expect(names(filterCommands(entries, 'exmple'))).toEqual(['example']);
    expect(names(filterCommands(entries, 'EXmplE'))).toEqual(['example']);
    expect(names(filterCommands(entries, 'Ex'))).toEqual(['example', 'exit']);
  });

  it('should rank exact > prefix > subsequence, stable within ranks', () => {
    const entries = [entry('echobox'), entry('example'), entry('exit'), entry('ex')];

    expect(names(filterCommands(entries, 'ex'))).toEqual([
      'ex', // exact
      'example', // prefix, input order
      'exit', // prefix, input order
      'echobox' // subsequence
    ]);
  });

  it('should treat a case-insensitive exact match as exact rank', () => {
    const entries = [entry('example'), entry('ex')];

    expect(names(filterCommands(entries, 'EX'))).toEqual(['ex', 'example']);
  });

  it('should exclude non-matching commands', () => {
    const entries = [entry('example'), entry('exit')];

    expect(names(filterCommands(entries, 'zzz'))).toEqual([]);
  });
});
