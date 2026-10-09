import {
  COMMANDS_SCHEMA,
  CommandsPayloadSchema,
  type CommandEntry,
  type PluginState
} from '../api/schemas.js';

/**
 * Pure helpers for turning `commands:1` plugin states into the single,
 * deduplicated command list used by autocomplete.
 *
 * Mirrors the merge rules from plans/commands-autocomplete-plan.md:
 * all publishing plugins contribute (inactive plugins keep their "last
 * known" state), duplicate command names dedupe first-wins in
 * `(pluginId, key)` order, and the final list is sorted by name.
 *
 * No MobX/Svelte dependencies — unit-testable in isolation.
 */

/** Deterministic codepoint order (matches the backend's `String::cmp`). */
function compareStrings(a: string, b: string): number {
  if (a < b) return -1;
  if (a > b) return 1;
  return 0;
}

/**
 * Merge the commands of every `commands:1` state into one sorted list.
 *
 * States are processed in `(pluginId, key)` order (the input array is
 * copied before sorting, never mutated); states whose content fails to
 * parse as a commands payload are skipped; duplicate command names keep
 * the first occurrence; the result is sorted by name.
 */
export function mergeCommandEntries(states: PluginState[]): CommandEntry[] {
  const relevant = states
    .filter(state => state.schema === COMMANDS_SCHEMA)
    .sort((a, b) => compareStrings(a.pluginId, b.pluginId) || compareStrings(a.key, b.key));

  const merged: CommandEntry[] = [];
  const seen = new Set<string>();
  for (const state of relevant) {
    let commands: CommandEntry[];
    try {
      commands = CommandsPayloadSchema.parse(JSON.parse(state.content)).commands;
    } catch {
      continue; // unparseable content — skip this state entirely
    }
    for (const entry of commands) {
      if (seen.has(entry.name)) continue; // first wins in (pluginId, key) order
      seen.add(entry.name);
      merged.push(entry);
    }
  }
  return merged.sort((a, b) => compareStrings(a.name, b.name));
}
