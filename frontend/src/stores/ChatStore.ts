import { makeAutoObservable, flowResult, reaction } from 'mobx';
import { yieldPromise } from '../util/async.js';
import type { ChatApi } from '../lib/api/ChatApi.js';
import type { Chat, Message, StreamChunkData, StreamFinishedData, StreamToolCallDelta, ToolInfo } from '../lib/api/schemas.js';
import { streamSubscribe, streamUnsubscribe, onStreamEvents, onToolsEvents } from '../lib/api/chatApiImpl.js';

/**
 * Message with queue flag for display.
 */
export interface DisplayMessage extends Message {
  isQueue: boolean;
}

/**
 * MobX store for the current chat state and message management.
 *
 * Async operations are written as generator PROTOTYPE methods. `makeAutoObservable`
 * auto-wraps generator methods into flows (actions wrapping a promise chain), so
 * calling e.g. `store.selectChat(1)` returns a CancellablePromise, not a suspended
 * generator. Where a flow needs an explicit promise from another auto-wrapped call
 * (e.g. `selectChat` internally calling `clearChat`), wrap the call with
 * `flowResult(...)` and `yield* yieldPromise(flowResult(...))`.
 *
 * State fields that drive reactive getters (`currentChatId`, `currentChat`,
 * `messages`, `queueMessages`, `loading`, `error`) are PUBLIC observable fields:
 * `#`-private class fields are NOT observable by MobX (see mobx-probe.test.ts).
 * Non-reactive dependencies (`#chatApi`, `#cleanupEvents`, `#cleanupQueueEvents`)
 * may stay private.
 */
export class ChatStore {
  #chatApi: ChatApi;
  #cleanupEvents: (() => void) | null = null;
  #cleanupQueueEvents: (() => void) | null = null;
  #cleanupStreamEvents: (() => void) | null = null;
  #cleanupToolsEvents: (() => void) | null = null;

  // Streaming lifecycle bookkeeping (non-reactive):
  // - generation invalidates in-flight #startStreaming attempts (race guard)
  // - #streamChatId remembers which chat to streamUnsubscribe on stop
  // - #lastStreamSeq dedupes chunks by sequence number
  #streamGeneration: number = 0;
  #streamChatId: number | null = null;
  #lastStreamSeq: number = 0;

  currentChatId: number | null = null;
  currentChat: Chat | null = null;
  messages: Message[] = [];
  queueMessages: Message[] = [];
  tools: ToolInfo[] = [];
  loading: boolean = false;
  error: string | null = null;

  // Streaming state
  streamingContent: string = '';
  streamingReasoningContent: string = '';
  streamingToolCalls: StreamToolCallDelta[] = [];
  streamingIsFinished: boolean = true;

  constructor(options: { chatApi: ChatApi }) {
    this.#chatApi = options.chatApi;
    makeAutoObservable(this);
  }

  /**
   * Get all messages (regular + queue) sorted by createdAt ASC.
   * Queue messages are marked with isQueue flag.
   */
  get allMessages(): DisplayMessage[] {
    const regular: DisplayMessage[] = this.messages.map(m => ({ ...m, isQueue: false }));
    const queue: DisplayMessage[] = this.queueMessages.map(m => ({ ...m, isQueue: true }));

    return [...regular, ...queue].sort((a, b) => {
      return new Date(a.createdAt).getTime() - new Date(b.createdAt).getTime();
    });
  }

  /**
   * Get the first message that is currently streaming.
   */
  get streamingMessage(): Message | null {
    return this.messages.find(m => m.isStreaming) ?? null;
  }

  /**
   * Get the current streaming content for display.
   * Returns null when streaming is finished and no content exists.
   */
  get streamContent(): { reasoningContent: string; content: string; toolCalls: StreamToolCallDelta[]; isFinished: boolean } | null {
    if (this.streamingIsFinished && !this.streamingContent && !this.streamingReasoningContent) {
      return null;
    }
    return {
      reasoningContent: this.streamingReasoningContent,
      content: this.streamingContent,
      toolCalls: this.streamingToolCalls,
      isFinished: this.streamingIsFinished
    };
  }

  /**
   * Get a map of tool call IDs to their results.
   * Tool results are stored in messages with role="tool" and a toolCallId.
   */
  get toolResults(): Map<string, string> {
    const results = new Map<string, string>();
    for (const message of this.messages) {
      if (message.role === 'tool' && message.toolCallId) {
        results.set(message.toolCallId, message.content);
      }
    }
    return results;
  }

  /**
   * Initialize streaming subscription system.
   * Sets up a MobX reaction keyed by the streaming chat id and automatically
   * subscribe/unsubscribe from streaming events. Keying by chat id (not the
   * message object) means harmless message replacements (messageUpdated,
   * reloads) do not re-trigger subscriptions mid-stream.
   * @returns Disposer function to clean up the reaction and stop streaming
   */
  init(): () => void {
    const disposer = reaction(
      () => this.streamingMessage?.chatId ?? null,
      (chatId) => {
        if (chatId !== null) {
          this.#startStreaming(chatId);
        } else {
          this.#stopStreaming();
        }
      },
      { fireImmediately: true }
    );

    return () => {
      disposer();
      this.#stopStreaming();
    };
  }

  /**
   * Start streaming subscription for a chat.
   *
   * Guarded by a generation counter: if a newer start/stop happens while the
   * subscribe request is in flight, this attempt is discarded instead of
   * registering a second (leaked) listener set.
   */
  async #startStreaming(chatId: number): Promise<void> {
    // Stop any existing streaming first (also invalidates in-flight attempts)
    this.#stopStreaming();

    const generation = ++this.#streamGeneration;

    // Reset streaming state
    this.streamingContent = '';
    this.streamingReasoningContent = '';
    this.streamingToolCalls = [];
    this.streamingIsFinished = false;

    try {
      // Subscribe to stream and get initial content
      const result = await streamSubscribe(chatId);

      // A newer start/stop happened while awaiting — discard this stale attempt
      if (generation !== this.#streamGeneration) {
        return;
      }

      this.streamingContent = result.content;
      this.streamingReasoningContent = result.reasoningContent;
      this.streamingToolCalls = result.toolCalls;
      this.streamingIsFinished = result.isFinished;
      this.#lastStreamSeq = result.seq;
      this.#streamChatId = chatId;

      // Register event listeners for stream updates
      this.#cleanupStreamEvents = onStreamEvents(chatId, {
        onStreamChunk: (data) => {
          this.#handleStreamChunk(data);
        },
        onStreamFinished: (data) => {
          this.#handleStreamFinished(data);
        }
      });
    } catch (error) {
      console.error('Failed to subscribe to stream:', error);
      this.error = error instanceof Error ? error.message : String(error);
    }
  }

  /**
   * Stop streaming subscription and cleanup.
   *
   * Removes the local event listeners, detaches the server-side stream
   * subscription (best effort), and invalidates any in-flight
   * #startStreaming attempt.
   */
  #stopStreaming(): void {
    // Invalidate any in-flight #startStreaming
    this.#streamGeneration++;

    if (this.#cleanupStreamEvents) {
      this.#cleanupStreamEvents();
      this.#cleanupStreamEvents = null;
    }

    // Detach the server-side stream subscription (best effort)
    const chatId = this.#streamChatId;
    this.#streamChatId = null;
    this.#lastStreamSeq = 0;
    if (chatId !== null) {
      streamUnsubscribe(chatId).catch((error) => {
        console.warn('Failed to unsubscribe from stream:', error);
      });
    }

    // Reset streaming state
    this.streamingContent = '';
    this.streamingReasoningContent = '';
    this.streamingToolCalls = [];
    this.streamingIsFinished = true;
  }

  /**
   * Handle incoming stream chunk data.
   *
   * Duplicates and stale events are dropped by sequence number: each chunk
   * carries a strictly increasing per-stream `seq`; anything not newer than
   * the last applied chunk is ignored.
   */
  #handleStreamChunk(data: StreamChunkData): void {
    if (data.seq <= this.#lastStreamSeq) {
      return;
    }
    this.#lastStreamSeq = data.seq;

    switch (data.type) {
      case 'contentDelta':
        if (data.content) {
          this.streamingContent += data.content;
        }
        break;
      case 'reasoningDelta':
        if (data.content) {
          this.streamingReasoningContent += data.content;
        }
        break;
      case 'toolCallDelta':
        if (data.toolCalls) {
          // Merge tool calls by ID
          for (const newCall of data.toolCalls) {
            const existing = this.streamingToolCalls.find(tc => tc.id === newCall.id);
            if (existing) {
              existing.arguments += newCall.arguments;
            } else {
              this.streamingToolCalls.push({ ...newCall });
            }
          }
        }
        break;
    }
  }

  /**
   * Handle stream finished event.
   *
   * Finished events from an older stream (seq below the last applied chunk)
   * are dropped; finishing is otherwise idempotent.
   */
  #handleStreamFinished(data: StreamFinishedData): void {
    if (data.seq < this.#lastStreamSeq) {
      return;
    }
    this.streamingIsFinished = true;
  }

  /**
   * Select a chat and load its messages.
   * @param chatId - Chat ID to select
   */
  *selectChat(chatId: number): Generator<unknown, void, unknown> {
    // Cleanup previous subscription
    yield* yieldPromise(flowResult(this.clearChat()));

    this.currentChatId = chatId;
    this.loading = true;
    this.error = null;

    try {
      // Subscribe to chat events
      yield* yieldPromise(this.#chatApi.subscribeChat(chatId));

      // Register event listeners for regular messages
      this.#cleanupEvents = this.#chatApi.onChatEvents(chatId, {
        onChatUpdated: ({ chat }) => {
          this.#handleChatUpdated(chat);
        },
        onMessageAdded: ({ message }) => {
          this.#handleMessageAdded(message);
        },
        onMessageUpdated: ({ message }) => {
          this.#handleMessageUpdated(message);
        },
        onMessageDeleted: ({ messageId }) => {
          this.#handleMessageDeleted(messageId);
        }
      });

      // Register event listeners for queue messages
      this.#cleanupQueueEvents = this.#chatApi.onQueueMessageEvents(chatId, {
        onQueueMessageAdded: ({ message }) => {
          this.#handleQueueMessageAdded(message);
        },
        onQueueMessageUpdated: ({ message }) => {
          this.#handleQueueMessageUpdated(message);
        },
        onQueueMessageDeleted: ({ messageId }) => {
          this.#handleQueueMessageDeleted(messageId);
        }
      });

      // Register event listeners for tools
      this.#cleanupToolsEvents = onToolsEvents(chatId, {
        onToolsUpdated: ({ tools }) => {
          this.#handleToolsUpdated(tools);
        }
      });

      // Load chat data
      const result = yield* yieldPromise(this.#chatApi.getChat(chatId));
      this.currentChat = result.chat;
      this.messages = result.messages;

      // Load queue messages
      const queueResult = yield* yieldPromise(this.#chatApi.getQueueMessages(chatId));
      this.queueMessages = queueResult.messages;

      // Load tools
      const toolsResult = yield* yieldPromise(this.#chatApi.getTools(chatId));
      this.tools = toolsResult.tools;
    } catch (error) {
      this.error = error instanceof Error ? error.message : String(error);
    } finally {
      this.loading = false;
    }
  }

  /**
   * Add a message to the queue.
   * @param chatId - Chat ID
   * @param role - Message role (e.g., "user")
   * @param content - Message content
   * @param tags - Optional tags
   */
  *addQueueMessage(chatId: number, role: string, content: string, tags: string[] = []): Generator<unknown, void, unknown> {
    try {
      yield* yieldPromise(this.#chatApi.addQueueMessage(chatId, role, content, tags));
    } catch (error) {
      this.error = error instanceof Error ? error.message : String(error);
      throw error;
    }
  }

  /**
   * Answer an assistant tool call by posting a tool-role message.
   *
   * The server broadcasts `messageAdded` for it; `toolResults` (and any UI
   * derived from it) updates reactively. Throws on failure so callers can
   * keep their controls enabled for a retry.
   *
   * @param chatId - Chat ID
   * @param toolCallId - The assistant tool call id being answered
   * @param content - Plain-text result (chosen option text or user message)
   */
  *addToolResult(chatId: number, toolCallId: string, content: string): Generator<unknown, void, unknown> {
    try {
      yield* yieldPromise(this.#chatApi.addMessage(chatId, 'tool', content, toolCallId));
    } catch (error) {
      this.error = error instanceof Error ? error.message : String(error);
      throw error;
    }
  }

  /**
   * Clear the current chat and unsubscribe.
   */
  *clearChat(): Generator<unknown, void, unknown> {
    // Cleanup event listeners
    if (this.#cleanupEvents) {
      this.#cleanupEvents();
      this.#cleanupEvents = null;
    }

    // Cleanup queue event listeners
    if (this.#cleanupQueueEvents) {
      this.#cleanupQueueEvents();
      this.#cleanupQueueEvents = null;
    }

    // Cleanup tools event listeners
    if (this.#cleanupToolsEvents) {
      this.#cleanupToolsEvents();
      this.#cleanupToolsEvents = null;
    }

    // Unsubscribe from previous chat
    const prevChatId = this.currentChatId;
    if (prevChatId) {
      try {
        yield* yieldPromise(this.#chatApi.unsubscribeChat(prevChatId));
      } catch (error) {
        console.warn('Failed to unsubscribe from chat:', error);
      }
    }

    this.currentChatId = null;
    this.currentChat = null;
    this.messages = [];
    this.queueMessages = [];
    this.tools = [];
    this.loading = false;
    this.error = null;
  }

  /**
   * Handle chat updated event.
   * Updates currentChat when the chat metadata (title, tags, etc.) changes.
   */
  #handleChatUpdated(chat: Chat): void {
    if (this.currentChat && this.currentChat.id === chat.id) {
      this.currentChat = chat;
    }
  }

  /**
   * Handle message added event.
   */
  #handleMessageAdded(message: Message): void {
    // Don't add if already exists
    if (this.messages.some(m => m.id === message.id)) {
      this.messages = this.messages.map(m => m.id === message.id ? message : m);
    } else {
      this.messages = [...this.messages, message];
    }

    // If this message was in the queue, remove it from queue
    this.queueMessages = this.queueMessages.filter(m => m.id !== message.id);
  }

  /**
   * Handle message updated event.
   */
  #handleMessageUpdated(message: Message): void {
    this.messages = this.messages.map(m => m.id === message.id ? message : m);
  }

  /**
   * Handle message deleted event.
   */
  #handleMessageDeleted(messageId: number): void {
    this.messages = this.messages.filter(m => m.id !== messageId);
  }

  /**
   * Handle queue message added event.
   */
  #handleQueueMessageAdded(message: Message): void {
    // Don't add if already exists
    if (this.queueMessages.some(m => m.id === message.id)) {
      this.queueMessages = this.queueMessages.map(m => m.id === message.id ? message : m);
    } else {
      this.queueMessages = [...this.queueMessages, message];
    }
  }

  /**
   * Handle queue message updated event.
   */
  #handleQueueMessageUpdated(message: Message): void {
    this.queueMessages = this.queueMessages.map(m => m.id === message.id ? message : m);
  }

  /**
   * Handle queue message deleted event.
   */
  #handleQueueMessageDeleted(messageId: number): void {
    this.queueMessages = this.queueMessages.filter(m => m.id !== messageId);
  }

  /**
   * Handle tools updated event.
   */
  #handleToolsUpdated(tools: ToolInfo[]): void {
    this.tools = tools;
  }
}