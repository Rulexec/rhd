import { describe, it, expect } from 'vitest';
import { mergeCommandEntries } from './states.js';
import { COMMANDS_SCHEMA, type CommandEntry, type PluginState } from '../api/schemas.js';

/**
 * Unit tests for merging commands:1 plugin states into one command list.
 *
 * Coverage references (plans/commands-autocomplete-plan.md, Step 5):
 * - merge across states, ignore other schemas
 * - (pluginId, key) ordering decides dedupe first-wins
 * - unparseable content is skipped
 * - output sorted by name
 */

function state(overrides: Partial<PluginState> = {}): PluginState {
  return {
    pluginId: 'plugin_a',
    key: 'commands',
    content: JSON.stringify({ commands: [] }),
    format: 'json',
    schema: COMMANDS_SCHEMA,
    version: 1,
    updatedAt: '2024-01-01 00:00:00',
    ...overrides
  };
}

function entry(name: string, overrides: Partial<CommandEntry> = {}): CommandEntry {
  return {
    name,
    steps: [{ type: 'prompt', role: 'user' }],
    ...overrides
  };
}

function commandsContent(...entries: CommandEntry[]): string {
  return JSON.stringify({ commands: entries });
}

describe('mergeCommandEntries', () => {
  it('should return an empty list for no states', () => {
    expect(mergeCommandEntries([])).toEqual([]);
  });

  it('should ignore states with other schemas', () => {
    const states = [
      state({ pluginId: 'plugin_mcp', schema: 'mcpStatus:1', content: '{"mcp":[]}' }),
      state({ pluginId: 'plugin_err', key: 'errors', schema: 'errors:1', content: '{}' })
    ];

    expect(mergeCommandEntries(states)).toEqual([]);
  });

  it('should merge commands from all commands:1 states sorted by name', () => {
    const states = [
      state({ pluginId: 'plugin_a', content: commandsContent(entry('zeta'), entry('alpha')) }),
      state({ pluginId: 'plugin_b', content: commandsContent(entry('mid')) })
    ];

    const merged = mergeCommandEntries(states);

    expect(merged.map(e => e.name)).toEqual(['alpha', 'mid', 'zeta']);
  });

  it('should keep parsed step shapes and descriptions', () => {
    const described: CommandEntry = {
      name: 'example',
      description: 'Insert the example prompt',
      steps: [
        { type: 'chat_tags', add: ['mcp_on'], remove: [], description: 'Enable MCP' },
        { type: 'message_tags', add: [], remove: [] },
        { type: 'prompt', role: 'user', description: 'Insert the example prompt' }
      ]
    };
    const states = [state({ content: commandsContent(described) })];

    expect(mergeCommandEntries(states)).toEqual([described]);
  });

  it('should dedupe by name with first-wins in (pluginId, key) order', () => {
    // plugin_b comes first in the input but sorts after plugin_a.
    const states = [
      state({
        pluginId: 'plugin_b',
        content: commandsContent(
          entry('shared', { description: 'from b' }),
          entry('only_b')
        )
      }),
      state({
        pluginId: 'plugin_a',
        content: commandsContent(
          entry('shared', { description: 'from a' }),
          entry('only_a')
        )
      })
    ];

    const merged = mergeCommandEntries(states);

    expect(merged.map(e => e.name)).toEqual(['only_a', 'only_b', 'shared']);
    expect(merged.find(e => e.name === 'shared')?.description).toBe('from a');
  });

  it('should order same-plugin states by key', () => {
    const states = [
      state({ key: 'zzz', content: commandsContent(entry('shared', { description: 'from zzz' })) }),
      state({ key: 'aaa', content: commandsContent(entry('shared', { description: 'from aaa' })) })
    ];

    expect(mergeCommandEntries(states).find(e => e.name === 'shared')?.description).toBe('from aaa');
  });

  it('should skip states with unparseable content', () => {
    const states = [
      state({ pluginId: 'plugin_bad', content: 'not json {' }),
      state({
        pluginId: 'plugin_bad2',
        content: JSON.stringify({ commands: [{ name: 'no_steps' }] }) // zod-invalid
      }),
      state({ pluginId: 'plugin_ok', content: commandsContent(entry('good')) })
    ];

    expect(mergeCommandEntries(states).map(e => e.name)).toEqual(['good']);
  });
});
