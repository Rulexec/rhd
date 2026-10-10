import type { CommandEntry } from '../api/schemas.js';

/**
 * Pure filtering for the command autocomplete list.
 *
 * A command matches when the (lowercased) query is a subsequence of its
 * (lowercased) name — including the empty query, which matches everything.
 * Matches are ranked exact > prefix > subsequence, stable within each rank.
 *
 * No MobX/Svelte dependencies — unit-testable in isolation.
 */

/** Match quality: 0 = exact, 1 = prefix, 2 = subsequence. Lower ranks first. */
type MatchRank = 0 | 1 | 2;

/** Rank a (already lowercased) query against a name, or null when it does not match. */
function matchRank(name: string, query: string): MatchRank | null {
  if (query === '') return 2; // empty query matches everything
  const lower = name.toLowerCase();
  if (lower === query) return 0;
  if (lower.startsWith(query)) return 1;

  // Greedy subsequence check, code-point-wise on both sides.
  const queryChars = Array.from(query);
  let matched = 0;
  for (const ch of lower) {
    if (matched < queryChars.length && ch === queryChars[matched]) matched++;
  }
  return matched === queryChars.length ? 2 : null;
}

/**
 * Filter commands for the typed autocomplete query (case-insensitive
 * subsequence on `name`), best matches first. Array.prototype.sort is
 * stable, so entries keep their input order within each rank.
 */
export function filterCommands(entries: CommandEntry[], query: string): CommandEntry[] {
  const queryLower = query.toLowerCase();
  const matched: { entry: CommandEntry; rank: MatchRank }[] = [];
  for (const entry of entries) {
    const rank = matchRank(entry.name, queryLower);
    if (rank !== null) matched.push({ entry, rank });
  }
  return matched.sort((a, b) => a.rank - b.rank).map(m => m.entry);
}
