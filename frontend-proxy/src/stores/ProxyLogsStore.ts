import { makeAutoObservable } from 'mobx';
import { ApiError } from '../lib/api/ProxyLogsApi.js';
import type { ProxyLogsApi } from '../lib/api/ProxyLogsApi.js';
import { DECISIONS_PAGE_SIZE } from '../lib/api/schemas.js';
import type {
  ChatDetail,
  ChatSummary,
  DecisionDetail,
  DecisionSummary,
  RequestDetail
} from '../lib/api/schemas.js';
import { fetchDecisionPages } from './decisionsPaging.js';
import type { DecisionsListState } from './decisionsPaging.js';
import { yieldPromise } from '../util/async.js';

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** The two views of the viewer, switched by the header tabs. */
export type ViewerView = 'chats' | 'decisions';

/**
 * Root store of the proxy-logs viewer.
 *
 * Async operations are generator prototype methods (auto-wrapped into flows by
 * makeAutoObservable — calling store.loadChats() returns a CancellablePromise
 * awaitable directly; use flowResult(...) when an explicitly-typed promise is
 * wanted, e.g. from components). Reactive state is stored in public fields.
 */
export class ProxyLogsStore {
  #api: ProxyLogsApi;

  // ---- view -------------------------------------------------------------
  /** Which tab is shown. The chat selection survives a switch to Decisions. */
  activeView: ViewerView = 'chats';

  // ---- chats list area -------------------------------------------------
  /** Raw chat list as served (already updated_at DESC). Public for MobX. */
  _chats: ChatSummary[] = [];
  chatsLoading: boolean = false;
  chatsError: string | null = null;

  // ---- chat detail area ------------------------------------------------
  selectedChatId: number | null = null;
  chatDetail: ChatDetail | null = null;
  detailLoading: boolean = false;
  detailError: string | null = null;

  // ---- request detail area ---------------------------------------------
  selectedRequestId: number | null = null;
  requestDetail: RequestDetail | null = null;
  /**
   * Where the drill-down renders: the seq of the message turn it follows
   * inline, 'tail' to follow the pending/error tail, or null for the bottom
   * section below the timeline (timeline-row placement / refresh fallback).
   */
  openRequestAnchor: number | 'tail' | null = null;

  // ---- decisions area ---------------------------------------------------
  /**
   * Rows of the decisions list on screen, as served (already newest first):
   * the first page plus every page loaded since. Older rows are loaded on
   * demand (loadMoreDecisions). Public for MobX.
   */
  _decisions: DecisionSummary[] = [];
  /** True once the list has been loaded successfully. */
  decisionsLoaded: boolean = false;
  decisionsLoading: boolean = false;
  /** Failure of the list itself (first load or refresh) — shown in place of the table. */
  decisionsError: string | null = null;
  /** Keyset cursor: the id to fetch older rows before. Null once the list ended. */
  decisionsCursor: number | null = null;
  /** Logged requests in total, as served with the last page. */
  decisionsTotal: number | null = null;
  decisionsLoadingMore: boolean = false;
  /** Failure of a "load more" — shown under the list; the rows on screen stay. */
  decisionsLoadMoreError: string | null = null;
  /**
   * Bumped whenever the list is replaced from its top (first load, refresh).
   * A "load more" in flight then was fetched against the old list and is dropped.
   */
  #decisionsEpoch = 0;
  selectedDecisionId: number | null = null;
  decisionDetail: DecisionDetail | null = null;

  // ---- refresh ----------------------------------------------------------
  refreshing: boolean = false;

  constructor(options: { api: ProxyLogsApi }) {
    this.#api = options.api;
    makeAutoObservable(this);
  }

  get chats(): ChatSummary[] {
    return this._chats;
  }

  get hasChats(): boolean {
    return this._chats.length > 0;
  }

  get decisions(): DecisionSummary[] {
    return this._decisions;
  }

  get hasDecisions(): boolean {
    return this._decisions.length > 0;
  }

  /** True while older rows than the ones on screen are left to load. */
  get hasMoreDecisions(): boolean {
    return this.decisionsCursor !== null;
  }

  /** Apply a fetched list: the rows on screen plus where the next page starts. */
  private applyDecisionsList(list: DecisionsListState): void {
    this._decisions = list.decisions;
    this.decisionsCursor = list.nextBefore;
    this.decisionsTotal = list.total;
  }

  /** Summary of the selected chat, or null when it is no longer in the list. */
  get selectedChat(): ChatSummary | null {
    return this._chats.find((chat) => chat.id === this.selectedChatId) ?? null;
  }

  /** Load the chat list (initial load; the refresh button uses refresh()). */
  *loadChats(): Generator<unknown, void, unknown> {
    this.chatsLoading = true;
    this.chatsError = null;
    try {
      const result = yield* yieldPromise(this.#api.listChats());
      this._chats = result.chats;
    } catch (error) {
      this.chatsError = errorMessage(error);
    } finally {
      this.chatsLoading = false;
    }
  }

  /** Open a chat: set selection, drop any open request, fetch its detail. */
  *openChat(chatId: number): Generator<unknown, void, unknown> {
    this.selectedChatId = chatId;
    this.selectedRequestId = null;
    this.requestDetail = null;
    this.openRequestAnchor = null;
    this.chatDetail = null;
    this.detailError = null;
    this.detailLoading = true;
    try {
      const detail = yield* yieldPromise(this.#api.getChatDetail(chatId));
      this.chatDetail = detail;
    } catch (error) {
      this.detailError = errorMessage(error);
    } finally {
      this.detailLoading = false;
    }
  }

  /**
   * Open one request's raw detail. `anchor` records where the drill-down
   * renders (turn seq / 'tail' for inline, null for the bottom section); see
   * openRequestAnchor. The fetched detail is applied only if the selection
   * still targets this request — a close or re-target mid-flight must not
   * resurrect a zombie detail.
   */
  *openRequest(
    requestId: number,
    anchor: number | 'tail' | null = null
  ): Generator<unknown, void, unknown> {
    this.selectedRequestId = requestId;
    this.openRequestAnchor = anchor;
    this.requestDetail = null;
    try {
      const detail = yield* yieldPromise(this.#api.getRequestDetail(requestId));
      // Stale-apply guard: the user may have closed (or re-targeted) the
      // drill-down while the fetch was in flight.
      if (this.selectedRequestId === requestId) {
        this.requestDetail = detail;
      }
    } catch (error) {
      // Surface in the detail area; the timeline stays usable.
      this.detailError = errorMessage(error);
    }
  }

  /** Close the request drill-down (does not touch the chat selection). */
  closeRequest(): void {
    this.selectedRequestId = null;
    this.requestDetail = null;
    this.openRequestAnchor = null;
  }

  /** Switch the tab. The decisions list is loaded the first time it is shown. */
  setView(view: ViewerView): void {
    this.activeView = view;
    if (view === 'decisions' && !this.decisionsLoaded && !this.decisionsLoading) {
      void this.loadDecisions();
    }
  }

  /** Load the first page of the decisions list (the refresh button uses refresh()). */
  *loadDecisions(): Generator<unknown, void, unknown> {
    this.decisionsLoading = true;
    this.decisionsError = null;
    this.decisionsLoadMoreError = null;
    const epoch = ++this.#decisionsEpoch;
    try {
      const result = yield* fetchDecisionPages(this.#api, DECISIONS_PAGE_SIZE);
      if (epoch !== this.#decisionsEpoch) {
        return;
      }
      this.applyDecisionsList(result);
      this.decisionsLoaded = true;
    } catch (error) {
      if (epoch === this.#decisionsEpoch) {
        this.decisionsError = errorMessage(error);
      }
    } finally {
      this.decisionsLoading = false;
    }
  }

  /**
   * Load the next page of decisions requests and append it. A no-op unless
   * the list is loaded with rows left. A failure keeps the rows on screen and
   * lands in decisionsLoadMoreError, unlike a failure of the list itself.
   */
  *loadMoreDecisions(): Generator<unknown, void, unknown> {
    if (!this.decisionsLoaded || this.decisionsLoading || this.decisionsLoadingMore) {
      return;
    }
    if (this.decisionsCursor === null) {
      return;
    }
    const epoch = this.#decisionsEpoch;
    const before = this.decisionsCursor;
    this.decisionsLoadingMore = true;
    this.decisionsLoadMoreError = null;
    try {
      const page = yield* yieldPromise(this.#api.listDecisions({ limit: DECISIONS_PAGE_SIZE, before }));
      // A refresh replaced the list mid-flight: this page was fetched against the old one.
      if (epoch !== this.#decisionsEpoch) {
        return;
      }
      this.applyDecisionsList({
        decisions: [...this._decisions, ...page.decisions],
        nextBefore: page.nextBefore,
        total: page.total
      });
    } catch (error) {
      if (epoch === this.#decisionsEpoch) {
        this.decisionsLoadMoreError = errorMessage(error);
      }
    } finally {
      this.decisionsLoadingMore = false;
    }
  }

  /**
   * Open one decision's raw detail below its row. The fetched detail is
   * applied only if the selection still targets this decision — a close or
   * re-target mid-flight must not resurrect a zombie detail.
   */
  *openDecision(decisionId: number): Generator<unknown, void, unknown> {
    this.selectedDecisionId = decisionId;
    this.decisionDetail = null;
    try {
      const detail = yield* yieldPromise(this.#api.getDecisionDetail(decisionId));
      if (this.selectedDecisionId === decisionId) {
        this.decisionDetail = detail;
      }
    } catch (error) {
      this.decisionsError = errorMessage(error);
    }
  }

  /** Close the open decision detail (does not touch the lists or the chat selection). */
  closeDecision(): void {
    this.selectedDecisionId = null;
    this.decisionDetail = null;
  }

  /**
   * Refresh button: re-fetch everything currently visible, preserving the
   * selections. The chats and the decisions parts are independent: each
   * reports its failure in its own error field and neither blocks the other.
   * A selection that no longer exists after the refresh is cleared (a 404
   * mid-refresh counts as vanished, not as an error).
   */
  *refresh(): Generator<unknown, void, unknown> {
    this.refreshing = true;
    try {
      this.chatsError = null;
      try {
        const result = yield* yieldPromise(this.#api.listChats());
        this._chats = result.chats;

        if (this.selectedChatId !== null) {
          const stillExists = this._chats.some((chat) => chat.id === this.selectedChatId);
          if (!stillExists) {
            this.clearSelection();
          } else {
            const detail = yield* yieldPromise(this.#api.getChatDetail(this.selectedChatId));
            this.chatDetail = detail;
            this.detailError = null;
          }
        }

        if (this.selectedRequestId !== null) {
          const stillPresent =
            this.chatDetail?.requests.some((r) => r.id === this.selectedRequestId) ?? false;
          if (!stillPresent) {
            this.closeRequest();
          } else {
            this.requestDetail = yield* yieldPromise(
              this.#api.getRequestDetail(this.selectedRequestId)
            );
          }
        }
      } catch (error) {
        if (error instanceof ApiError && error.status === 404) {
          this.clearSelection();
        } else {
          this.chatsError = errorMessage(error);
        }
      }

      // The decisions list is reloaded once it has been loaded — as many rows
      // as are on screen; a selection missing from the refreshed list is
      // closed, else its detail is refetched.
      if (this.decisionsLoaded) {
        this.decisionsError = null;
        this.decisionsLoadMoreError = null;
        try {
          const result = yield* fetchDecisionPages(this.#api, this._decisions.length);
          this.#decisionsEpoch++;
          this.applyDecisionsList(result);
          if (this.selectedDecisionId !== null) {
            const stillExists = this._decisions.some(
              (decision) => decision.id === this.selectedDecisionId
            );
            if (!stillExists) {
              this.closeDecision();
            } else {
              this.decisionDetail = yield* yieldPromise(
                this.#api.getDecisionDetail(this.selectedDecisionId)
              );
            }
          }
        } catch (error) {
          if (error instanceof ApiError && error.status === 404) {
            this.closeDecision();
          } else {
            this.decisionsError = errorMessage(error);
          }
        }
      }
    } finally {
      this.refreshing = false;
    }
  }

  /** Drop chat + request selection and related detail state. */
  clearSelection(): void {
    this.selectedChatId = null;
    this.chatDetail = null;
    this.detailError = null;
    this.closeRequest();
  }
}
