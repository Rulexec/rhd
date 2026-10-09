import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, cleanup, fireEvent } from '@testing-library/svelte';
import ChatListHarness from './ChatListHarness.svelte';
import { ConnectionStore } from '../../stores/ConnectionStore.js';
import { buildChatTree } from '../chatTree.js';
import type { AppStore } from '../../stores/AppStore.js';
import type { Chat } from '../api/schemas.js';

const mockChat: Chat = {
  id: 1,
  title: 'Test Chat',
  createdAt: '2024-01-01T00:00:00Z',
  updatedAt: '2024-01-01T00:00:00Z',
  tags: [],
  version: 1
};

/**
 * Build a mocked AppStore for ChatList component tests.
 * `chatsList` exposes observable-backed getters so mobxObservable tracks them.
 * `chatTree`/`autoExpandIds` mirror the real ChatsListStore additions for the
 * hierarchical chats list (see plans/frontend-hierarchical-chats-list.md).
 */
function createMockAppStore(options: {
  chats: Chat[];
  loading?: boolean;
  error?: string | null;
  connectionConnected?: boolean;
  autoExpandIds?: Set<number>;
}) {
  const connection = new ConnectionStore();
  if (options.connectionConnected !== false) {
    connection.setConnected();
  }

  const chatsList = {
    _chats: options.chats,
    autoExpandIds: options.autoExpandIds ?? new Set<number>(),
    loading: options.loading ?? false,
    error: options.error ?? null,
    createNewChat: vi.fn().mockResolvedValue(2),
    deleteAllChats: vi.fn().mockResolvedValue(true),
    get chats() {
      return [...this._chats];
    },
    get hasChats() {
      return this._chats.length > 0;
    },
    get chatTree() {
      return buildChatTree(this._chats);
    }
  };

  const appStore = {
    connection,
    chatsList
  } as unknown as AppStore;

  return { appStore, chatsList };
}

function hierarchyChats(): Chat[] {
  return [
    { ...mockChat, id: 1, title: 'Root Chat', updatedAt: '2024-01-02T00:00:00Z', tags: ['root:1'] },
    {
      ...mockChat,
      id: 2,
      title: 'Sub Chat',
      updatedAt: '2024-01-03T00:00:00Z',
      tags: ['parent:1', 'root:1', 'sub_chat:call:call_abc', 'work']
    }
  ];
}

afterEach(() => {
  cleanup();
});

describe('ChatList', () => {
  it('should render empty state when no chats', () => {
    const { appStore } = createMockAppStore({ chats: [] });

    const { getByText } = render(ChatListHarness, { props: { appStore } });

    expect(getByText('No chats yet')).toBeTruthy();
  });

  it('should render chat list', () => {
    const { appStore } = createMockAppStore({ chats: [mockChat] });

    const { getByText } = render(ChatListHarness, { props: { appStore } });

    expect(getByText('Test Chat')).toBeTruthy();
    expect(getByText('Delete All Chats')).toBeTruthy();
  });

  it('should call createNewChat and dispatch chatSelect on button click', async () => {
    const { appStore, chatsList } = createMockAppStore({ chats: [] });
    const onChatSelect = vi.fn();

    const { getByText } = render(ChatListHarness, {
      props: { appStore, onChatSelect }
    });

    await fireEvent.click(getByText('+ New Chat'));

    expect(chatsList.createNewChat).toHaveBeenCalled();
    expect(onChatSelect).toHaveBeenCalledWith({ chatId: 2 });
  });

  it('should call deleteAllChats on confirm', async () => {
    const { appStore, chatsList } = createMockAppStore({ chats: [mockChat] });

    const { getByText } = render(ChatListHarness, { props: { appStore } });

    // Open the delete-all modal
    await fireEvent.click(getByText('Delete All Chats'));
    // Confirm
    await fireEvent.click(getByText('Delete All'));

    expect(chatsList.deleteAllChats).toHaveBeenCalled();
  });
});

describe('ChatList hierarchy', () => {
  it('should hide sub-chats when the root is collapsed by default', () => {
    const { appStore } = createMockAppStore({ chats: hierarchyChats() });

    const { getByText, queryByText } = render(ChatListHarness, { props: { appStore } });

    expect(getByText('Root Chat')).toBeTruthy();
    expect(queryByText('Sub Chat')).toBe(null);
  });

  it('should show the child-count badge on a collapsed root', () => {
    const { appStore } = createMockAppStore({ chats: hierarchyChats() });

    const { getByText } = render(ChatListHarness, { props: { appStore } });

    // One collapsed sub-chat on the root.
    expect(getByText('1')).toBeTruthy();
  });

  it('should expand and collapse sub-chats via the chevron', async () => {
    const { appStore } = createMockAppStore({ chats: hierarchyChats() });

    const { getByRole, getByText, queryByText } = render(ChatListHarness, { props: { appStore } });

    const chevron = getByRole('button', { name: 'Expand sub-chats' });
    await fireEvent.click(chevron);

    expect(getByText('Sub Chat')).toBeTruthy();
    expect(chevron.getAttribute('aria-expanded')).toBe('true');

    await fireEvent.click(getByRole('button', { name: 'Collapse sub-chats' }));

    expect(queryByText('Sub Chat')).toBe(null);
  });

  it('should not select the chat when the chevron is clicked', async () => {
    const { appStore } = createMockAppStore({ chats: hierarchyChats() });
    const onChatSelect = vi.fn();

    const { getByRole } = render(ChatListHarness, { props: { appStore, onChatSelect } });

    await fireEvent.click(getByRole('button', { name: 'Expand sub-chats' }));

    expect(onChatSelect).not.toHaveBeenCalled();
  });

  it('should render the tree expanded from store autoExpandIds', () => {
    const { appStore } = createMockAppStore({
      chats: hierarchyChats(),
      autoExpandIds: new Set([1])
    });

    const { getByText } = render(ChatListHarness, { props: { appStore } });

    expect(getByText('Root Chat')).toBeTruthy();
    expect(getByText('Sub Chat')).toBeTruthy();
  });

  it('should let a manual collapse override store autoExpand', async () => {
    const { appStore } = createMockAppStore({
      chats: hierarchyChats(),
      autoExpandIds: new Set([1])
    });

    const { getByRole, queryByText } = render(ChatListHarness, { props: { appStore } });

    await fireEvent.click(getByRole('button', { name: 'Collapse sub-chats' }));

    expect(queryByText('Sub Chat')).toBe(null);
  });

  it('should hide structural tags from list chips but keep user tags', async () => {
    const { appStore } = createMockAppStore({ chats: hierarchyChats() });

    const { getByRole, getByText, queryByText } = render(ChatListHarness, { props: { appStore } });

    // Expand the root so the sub-chat row (and its tag chips) render.
    await fireEvent.click(getByRole('button', { name: 'Expand sub-chats' }));

    // Structural metadata never renders as a chip; the user tag does.
    expect(queryByText('parent:1')).toBe(null);
    expect(queryByText('root:1')).toBe(null);
    expect(queryByText('sub_chat:call:call_abc')).toBe(null);
    expect(getByText('work')).toBeTruthy();
  });
});
