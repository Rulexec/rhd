import { describe, it, expect } from 'vitest';
import {
  parentTagId,
  rootTagId,
  isStructuralTag,
  displayTags,
  buildChatTree,
  flattenChatTree,
  ancestorIds,
  type ChatTreeNode
} from './chatTree.js';
import type { Chat } from './api/schemas.js';

/**
 * Unit tests for the pure chat-tree helpers (hierarchical chats list).
 *
 * Coverage references (plans/frontend-hierarchical-chats-list.md, Step 1):
 * - flat tree for tag-less chats, root order by updatedAt DESC
 * - A→B→C nesting, children id ASC
 * - subtreeUpdatedAt bubbling drives root ordering
 * - orphan root-fallback and top-level promotion
 * - root self-tag, cycle and malformed-tag guards
 * - flatten collapsed/expanded with depths and childCount
 * - displayTags filtering
 */

function chat(id: number, overrides: Partial<Chat> = {}): Chat {
  return {
    id,
    title: `Chat ${id}`,
    createdAt: '2024-01-01T00:00:00Z',
    updatedAt: '2024-01-01T00:00:00Z',
    tags: [],
    version: 1,
    ...overrides
  };
}

/** Project a tree to a plain {id, children} shape for structural assertions. */
function project(nodes: ChatTreeNode[]): unknown {
  return nodes.map(node => ({ id: node.chat.id, children: project(node.children) }));
}

describe('parentTagId / rootTagId', () => {
  it('should parse the first well-formed numeric tag', () => {
    expect(parentTagId(['parent:12'])).toBe(12);
    expect(parentTagId(['other', 'parent:3', 'parent:4'])).toBe(3);
    expect(rootTagId(['root:7', 'root:9'])).toBe(7);
  });

  it('should return null for missing or malformed tags', () => {
    expect(parentTagId([])).toBe(null);
    expect(parentTagId(['parent:'])).toBe(null);
    expect(parentTagId(['parent:abc'])).toBe(null);
    expect(parentTagId(['parent:1x'])).toBe(null);
    expect(parentTagId(['parent:-5'])).toBe(null);
    expect(parentTagId(['parent:5 ', 'root:1'])).toBe(null);
    expect(rootTagId(['root:1x'])).toBe(null);
    expect(rootTagId(['parent:5'])).toBe(null);
  });
});

describe('isStructuralTag / displayTags', () => {
  it('should recognize exactly the three structural prefixes', () => {
    expect(isStructuralTag('parent:5')).toBe(true);
    expect(isStructuralTag('root:5')).toBe(true);
    expect(isStructuralTag('sub_chat:call:abc')).toBe(true);
    expect(isStructuralTag('paused')).toBe(false);
    expect(isStructuralTag('worktree:wt1')).toBe(false);
  });

  it('should filter structural tags but keep paused and user tags', () => {
    expect(
      displayTags(['parent:1', 'root:1', 'sub_chat:call:x', 'paused', 'work'])
    ).toEqual(['paused', 'work']);
  });
});

describe('buildChatTree', () => {
  it('should produce a flat tree for tag-less chats ordered by updatedAt DESC', () => {
    const chats = [
      chat(1, { updatedAt: '2024-01-01T00:00:00Z' }),
      chat(2, { updatedAt: '2024-01-03T00:00:00Z' }),
      chat(3, { updatedAt: '2024-01-02T00:00:00Z' })
    ];

    const tree = buildChatTree(chats);

    expect(project(tree)).toEqual([{ id: 2, children: [] }, { id: 3, children: [] }, { id: 1, children: [] }]);
  });

  it('should nest children under their parent tag', () => {
    const chats = [
      chat(1, { tags: ['root:1'] }),
      chat(2, { tags: ['parent:1', 'root:1'] }),
      chat(3, { tags: ['parent:2', 'root:1'] })
    ];

    const tree = buildChatTree(chats);

    expect(project(tree)).toEqual([
      { id: 1, children: [{ id: 2, children: [{ id: 3, children: [] }] }] }
    ]);
  });

  it('should order siblings by id ASC regardless of updatedAt', () => {
    const chats = [
      chat(1),
      chat(3, { tags: ['parent:1'], updatedAt: '2024-01-05T00:00:00Z' }),
      chat(2, { tags: ['parent:1'], updatedAt: '2024-01-01T00:00:00Z' })
    ];

    const tree = buildChatTree(chats);

    expect(project(tree)).toEqual([
      { id: 1, children: [{ id: 2, children: [] }, { id: 3, children: [] }] }
    ]);
  });

  it('should bubble roots by subtree max updatedAt', () => {
    // Tree A is newer than tree B only because of A's sub-chat activity.
    const chats = [
      chat(10, { updatedAt: '2024-01-01T00:00:00Z' }), // root B (older)
      chat(20, { updatedAt: '2024-01-02T00:00:00Z' }), // root A
      chat(21, { tags: ['parent:20'], updatedAt: '2024-01-06T00:00:00Z' })
    ];

    const tree = buildChatTree(chats);

    expect(tree.map(node => node.chat.id)).toEqual([20, 10]);
    expect(tree[0]!.subtreeUpdatedAt).toBe(Date.parse('2024-01-06T00:00:00Z'));
    expect(tree[1]!.subtreeUpdatedAt).toBe(Date.parse('2024-01-01T00:00:00Z'));
  });

  it('should attach an orphan under its root chat when the parent is missing', () => {
    // Parent 2 was deleted; the orphan still carries root:1.
    const chats = [
      chat(1, { tags: ['root:1'] }),
      chat(3, { tags: ['parent:2', 'root:1'] })
    ];

    const tree = buildChatTree(chats);

    expect(project(tree)).toEqual([{ id: 1, children: [{ id: 3, children: [] }] }]);
  });

  it('should promote an orphan to top-level when root is missing too', () => {
    const chats = [
      chat(1, { updatedAt: '2024-01-01T00:00:00Z' }),
      chat(3, { tags: ['parent:2', 'root:2'], updatedAt: '2024-01-02T00:00:00Z' }),
      // 3's own child still nests normally under the promoted chat.
      chat(4, { tags: ['parent:3', 'root:2'] })
    ];

    const tree = buildChatTree(chats);

    expect(project(tree)).toEqual([
      { id: 3, children: [{ id: 4, children: [] }] },
      { id: 1, children: [] }
    ]);
  });

  it('should never treat a root self-tag as a self-parent', () => {
    const chats = [chat(1, { tags: ['root:1'] }), chat(2, { tags: ['parent:1', 'root:1'] })];

    const tree = buildChatTree(chats);

    expect(project(tree)).toEqual([{ id: 1, children: [{ id: 2, children: [] }] }]);
  });

  it('should promote cycle members to top-level without hanging', () => {
    // Manual tag editing can create a mutual parent reference.
    const chats = [
      chat(1, { tags: ['parent:2'], updatedAt: '2024-01-01T00:00:00Z' }),
      chat(2, { tags: ['parent:1'], updatedAt: '2024-01-02T00:00:00Z' }),
      chat(3, { tags: ['parent:2'] })
    ];

    const tree = buildChatTree(chats);

    // 1 and 2 are promoted (2 first — newer subtree); 3 follows its existing parent 2.
    expect(project(tree)).toEqual([
      { id: 2, children: [{ id: 3, children: [] }] },
      { id: 1, children: [] }
    ]);
  });

  it('should ignore malformed parent/root tags', () => {
    const chats = [chat(1), chat(2, { tags: ['parent:abc', 'root:1x'] })];

    const tree = buildChatTree(chats);

    expect(project(tree)).toEqual([{ id: 1, children: [] }, { id: 2, children: [] }]);
  });
});

describe('flattenChatTree', () => {
  const chats = [
    chat(1, { updatedAt: '2024-01-01T00:00:00Z' }),
    chat(2, { tags: ['parent:1'], updatedAt: '2024-01-02T00:00:00Z' }),
    chat(3, { tags: ['parent:2'], updatedAt: '2024-01-03T00:00:00Z' })
  ];
  const tree = buildChatTree(chats);

  it('should emit only roots when collapsed', () => {
    const rows = flattenChatTree(tree, new Set());

    expect(rows.map(row => ({ id: row.chat.id, depth: row.depth, childCount: row.childCount }))).toEqual([
      { id: 1, depth: 0, childCount: 1 }
    ]);
  });

  it('should emit descendants depth-first when ancestors are expanded', () => {
    const rows = flattenChatTree(tree, new Set([1, 2]));

    expect(rows.map(row => ({ id: row.chat.id, depth: row.depth, childCount: row.childCount }))).toEqual([
      { id: 1, depth: 0, childCount: 1 },
      { id: 2, depth: 1, childCount: 1 },
      { id: 3, depth: 2, childCount: 0 }
    ]);
  });

  it('should hide descendants of a collapsed inner node', () => {
    const rows = flattenChatTree(tree, new Set([1]));

    expect(rows.map(row => row.chat.id)).toEqual([1, 2]);
    expect(rows[1]!.childCount).toBe(1);
  });
});

describe('ancestorIds', () => {
  it('should walk parent links nearest first, excluding the starting chat', () => {
    const chats = [
      chat(1),
      chat(2, { tags: ['parent:1'] }),
      chat(3, { tags: ['parent:2'] })
    ];
    const byId = new Map(chats.map(c => [c.id, c]));

    expect(ancestorIds(chats[2]!, byId)).toEqual([2, 1]);
  });

  it('should return empty for a root chat', () => {
    const byId = new Map([[1, chat(1)]]);
    expect(ancestorIds(byId.get(1)!, byId)).toEqual([]);
  });

  it('should stop at a missing parent', () => {
    const orphan = chat(3, { tags: ['parent:2', 'root:1'] });
    const byId = new Map([[1, chat(1)], [3, orphan]]);

    expect(ancestorIds(orphan, byId)).toEqual([]);
  });

  it('should be cycle-safe and ignore a self-parent tag', () => {
    const a = chat(1, { tags: ['parent:2'] });
    const b = chat(2, { tags: ['parent:1'] });
    const byId = new Map([[1, a], [2, b]]);

    expect(ancestorIds(a, byId)).toEqual([2]);
    const selfRef = chat(5, { tags: ['parent:5'] });
    expect(ancestorIds(selfRef, new Map([[5, selfRef]]))).toEqual([]);
  });
});
