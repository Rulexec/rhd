import type { Chat } from './api/schemas.js';

/**
 * Pure helpers for rendering the chats list hierarchically from the structural
 * tags written by `rhd_plugin_sub_chat`:
 *
 * - `parent:<chatId>` — direct parent link
 * - `root:<chatId>` — topmost-ancestor lineage (the root chat self-tags on first spawn)
 * - `sub_chat:call:<toolCallId>` — tool-call → subchat link (never used for hierarchy)
 *
 * No MobX/Svelte dependencies — unit-testable in isolation.
 */

const PARENT_PREFIX = 'parent:';
const ROOT_PREFIX = 'root:';
const CALL_PREFIX = 'sub_chat:call:';

/** A chat plus its resolved descendants, with subtree metadata for root ordering. */
export interface ChatTreeNode {
  chat: Chat;
  children: ChatTreeNode[];
  /** Max `updatedAt` (epoch ms) over this node and all its descendants. */
  subtreeUpdatedAt: number;
}

/** A flattened, depth-first row of the tree for list rendering. */
export interface ChatTreeRow {
  chat: Chat;
  depth: number;
  childCount: number;
}

/** Parse `<n>` from `prefix + <n>`; strict non-negative integer, no trailing junk. */
function parseTagId(tag: string, prefix: string): number | null {
  if (!tag.startsWith(prefix)) return null;
  const rest = tag.slice(prefix.length);
  if (!/^\d+$/.test(rest)) return null;
  return Number(rest);
}

/** The first well-formed numeric `parent:<n>` tag, if any. */
export function parentTagId(tags: string[]): number | null {
  for (const tag of tags) {
    const id = parseTagId(tag, PARENT_PREFIX);
    if (id !== null) return id;
  }
  return null;
}

/** The first well-formed numeric `root:<n>` tag, if any. */
export function rootTagId(tags: string[]): number | null {
  for (const tag of tags) {
    const id = parseTagId(tag, ROOT_PREFIX);
    if (id !== null) return id;
  }
  return null;
}

/**
 * True for the sub-chat structural tags (`parent:*`, `root:*`, `sub_chat:call:*`)
 * that are internal metadata, hidden from chat list chips and tag suggestions.
 */
export function isStructuralTag(tag: string): boolean {
  return (
    tag.startsWith(PARENT_PREFIX) ||
    tag.startsWith(ROOT_PREFIX) ||
    tag.startsWith(CALL_PREFIX)
  );
}

/** Tags visible to users in the chat list (structural metadata filtered out). */
export function displayTags(tags: string[]): string[] {
  return tags.filter(tag => !isStructuralTag(tag));
}

/**
 * Build the chat hierarchy. Rules:
 *
 * 1. Root = chat without a valid numeric `parent:` tag (its own `root:<self>`
 *    tag never makes it a child of itself).
 * 2. Child of P = chat whose `parent:` tag points at an existing chat P.
 *    Children are ordered by `id` ASC (spawn order).
 * 3. Orphan (parent missing — e.g. deleted): attach under the chat named by
 *    its `root:<R>` tag when R exists and R ≠ self; otherwise promote to
 *    top-level. Promoted chats keep their own descendants.
 * 4. Cycle guard (manual `parent:` tags can be added via the chat header tag
 *    input): any chat whose raw parent chain loops is promoted to top-level.
 * 5. Roots are sorted by subtree max `updatedAt` DESC — an active sub-chat
 *    bubbles its tree to the top.
 */
export function buildChatTree(chats: Chat[]): ChatTreeNode[] {
  const byId = new Map(chats.map(chat => [chat.id, chat]));

  // Raw attach target per chat (null = top-level), before cycle elimination.
  const rawAttach = new Map<number, number | null>();
  for (const chat of chats) {
    const parentId = parentTagId(chat.tags);
    const parent = parentId !== null && parentId !== chat.id ? byId.get(parentId) : undefined;
    if (parent) {
      rawAttach.set(chat.id, parentId);
      continue;
    }

    // Orphan: fall back to the root-lineage chat when it exists.
    const rootId = rootTagId(chat.tags);
    if (rootId !== null && rootId !== chat.id && byId.has(rootId)) {
      rawAttach.set(chat.id, rootId);
      continue;
    }

    rawAttach.set(chat.id, null);
  }

  // Cycle elimination: walk raw links upward; a chat that can reach itself
  // again is part of a loop and gets promoted to top-level.
  const attach = new Map<number, number | null>();
  for (const chat of chats) {
    let cursor = rawAttach.get(chat.id) ?? null;
    let cyclic = false;
    const steps = chats.length;
    for (let i = 0; i < steps && cursor !== null; i++) {
      if (cursor === chat.id) {
        cyclic = true;
        break;
      }
      cursor = rawAttach.get(cursor) ?? null;
    }
    attach.set(chat.id, cyclic ? null : (rawAttach.get(chat.id) ?? null));
  }

  // Group children per attach target, in spawn order (id ASC).
  const childrenOf = new Map<number, Chat[]>();
  for (const chat of chats) {
    const target = attach.get(chat.id) ?? null;
    if (target === null) continue;
    const siblings = childrenOf.get(target) ?? [];
    siblings.push(chat);
    childrenOf.set(target, siblings);
  }
  for (const siblings of childrenOf.values()) {
    siblings.sort((a, b) => a.id - b.id);
  }

  // Materialize nodes lazily (cycles are gone, so recursion terminates).
  const nodes = new Map<number, ChatTreeNode>();
  function nodeFor(chat: Chat): ChatTreeNode {
    const existing = nodes.get(chat.id);
    if (existing) return existing;
    const node: ChatTreeNode = {
      chat,
      children: [],
      subtreeUpdatedAt: Date.parse(chat.updatedAt)
    };
    nodes.set(chat.id, node);
    for (const child of childrenOf.get(chat.id) ?? []) {
      node.children.push(nodeFor(child));
    }
    for (const child of node.children) {
      node.subtreeUpdatedAt = Math.max(node.subtreeUpdatedAt, child.subtreeUpdatedAt);
    }
    return node;
  }

  const topLevel = chats
    .filter(chat => (attach.get(chat.id) ?? null) === null)
    .map(chat => nodeFor(chat));
  topLevel.sort((a, b) => b.subtreeUpdatedAt - a.subtreeUpdatedAt);
  return topLevel;
}

/**
 * Flatten the tree depth-first for rendering. Descendants of a node are
 * emitted only when the node's chat id is in `expanded`.
 */
export function flattenChatTree(nodes: ChatTreeNode[], expanded: Set<number>): ChatTreeRow[] {
  const rows: ChatTreeRow[] = [];
  function walk(node: ChatTreeNode, depth: number): void {
    rows.push({ chat: node.chat, depth, childCount: node.children.length });
    if (expanded.has(node.chat.id)) {
      for (const child of node.children) {
        walk(child, depth + 1);
      }
    }
  }
  for (const node of nodes) {
    walk(node, 0);
  }
  return rows;
}

/**
 * Ancestor chat ids of `chat` following `parent:` links (no root fallback),
 * nearest first, excluding `chat` itself. Cycle-safe; stops at missing or
 * malformed links. Used to auto-expand the ancestor chain of a newly
 * spawned sub-chat.
 */
export function ancestorIds(chat: Chat, byId: Map<number, Chat>): number[] {
  const ancestors: number[] = [];
  const visited = new Set<number>([chat.id]);
  let cursor: Chat | undefined = chat;
  while (cursor !== undefined) {
    const parentId = parentTagId(cursor.tags);
    if (parentId === null || parentId === cursor.id || visited.has(parentId)) break;
    const parent: Chat | undefined = byId.get(parentId);
    if (parent === undefined) break;
    ancestors.push(parentId);
    visited.add(parentId);
    cursor = parent;
  }
  return ancestors;
}
