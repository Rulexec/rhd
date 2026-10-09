//! Integration tests for `ChatMonitor` (the crate's first `tests/` suite —
//! created in sub-chats-improvements phase 4 for the `on_chat_removed`
//! callback; phases 5–7 of that milestone extend this file with tag
//! freshness, subscription tolerance, and connection-loss coverage).
//!
//! Conventions per the e2e rules in memory/development.md: convergence via
//! polling loops inside a `timeout` bound, never fixed sleeps.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rhd_chat_api::{
    AddMessageParams, CreateChatParams, DeleteChatParams, ListChatsParams, RegisterPluginParams,
    UpdateChatParams,
};
use rhd_chat_client::{ChatClient, ChatMonitor, ChatState, ClientError};
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};

/// Ephemeral-port, in-memory chat server (same recipe as the sub-chat
/// plugin's tests/common/bootstrap.rs). The JoinHandle doubles as the
/// kill switch for later phases (abort()).
async fn start_server() -> (String, tokio::task::JoinHandle<()>) {
    let config = rhd_chat_server::config::Config {
        host: "127.0.0.1".to_string(),
        port: 0,
        db_path: ":memory:".to_string(),
        clear_pending_acks: false,
    };
    let (port, handle) = rhd_chat_server::server::start(config)
        .await
        .expect("chat server must start");
    (format!("ws://127.0.0.1:{port}/"), handle)
}

/// Poll bound for every convergence check in this suite.
const WAIT: Duration = Duration::from_secs(10);

/// `on_chat_removed` fires for a chat deleted while monitored: client A
/// builds a monitor, client B creates a chat, the test converges on the
/// monitor knowing it (poll `get_chat_state`), B deletes it, and the
/// registered callback must receive the chat id within the poll bound
/// (oneshot → `timeout(WAIT, rx)`).
#[tokio::test]
async fn on_chat_removed_fires_for_deleted_chat() {
    let (url, _server) = start_server().await;

    let client_a = ChatClient::connect(&url)
        .await
        .expect("monitor client connect failed");
    client_a
        .register_plugin(RegisterPluginParams {
            plugin_id: "chat-monitor-test-a".to_string(),
        })
        .await
        .expect("monitor client registration failed");
    let monitor = client_a
        .create_chat_monitor()
        .await
        .expect("monitor creation failed");

    let client_b = ChatClient::connect(&url)
        .await
        .expect("driver client connect failed");
    client_b
        .register_plugin(RegisterPluginParams {
            plugin_id: "chat-monitor-test-b".to_string(),
        })
        .await
        .expect("driver client registration failed");
    let chat_b = client_b
        .create_chat(CreateChatParams {
            title: "doomed".to_string(),
            tags: vec![],
        })
        .await
        .expect("createChat failed")
        .chat_id;

    // Converge: the monitor must demonstrably know the chat before the
    // deletion scenario starts.
    timeout(WAIT, async {
        loop {
            if monitor.get_chat_state(chat_b).await.is_some() {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("monitor never learned about the created chat");

    // The callback must be `Fn` (callable repeatedly), while a oneshot
    // sender is consumed on send — take it out of the Option on first fire.
    let (tx, rx) = oneshot::channel();
    let tx = std::sync::Mutex::new(Some(tx));
    monitor
        .on_chat_removed(move |chat_id| {
            if let Some(tx) = tx.lock().unwrap().take() {
                let _ = tx.send(chat_id);
            }
        })
        .await;

    client_b
        .delete_chat(DeleteChatParams { chat_id: chat_b })
        .await
        .expect("deleteChat failed");

    let removed = timeout(WAIT, rx)
        .await
        .expect("on_chat_removed never fired for the deleted chat")
        .expect("callback channel dropped unexpectedly");
    assert_eq!(removed, chat_b);
}

/// Shared tag-freshness setup: client A runs a `ChatMonitor` over a fresh
/// server; driver client B creates a chat. Returns the monitor, the driver,
/// and the chat id once the monitor has demonstrably learned the chat
/// (convergence polling, no fixed sleeps).
async fn monitor_over_created_chat(title: &str) -> (ChatMonitor, ChatClient, i64) {
    let (url, _server) = start_server().await;

    let client_a = ChatClient::connect(&url)
        .await
        .expect("monitor client connect failed");
    client_a
        .register_plugin(RegisterPluginParams {
            plugin_id: "chat-monitor-test-a".to_string(),
        })
        .await
        .expect("monitor client registration failed");
    let monitor = client_a
        .create_chat_monitor()
        .await
        .expect("monitor creation failed");

    let client_b = ChatClient::connect(&url)
        .await
        .expect("driver client connect failed");
    client_b
        .register_plugin(RegisterPluginParams {
            plugin_id: "chat-monitor-test-b".to_string(),
        })
        .await
        .expect("driver client registration failed");
    let chat_id = client_b
        .create_chat(CreateChatParams {
            title: title.to_string(),
            tags: vec![],
        })
        .await
        .expect("createChat failed")
        .chat_id;

    timeout(WAIT, async {
        loop {
            if monitor.get_chat_state(chat_id).await.is_some() {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("monitor never learned about the created chat");

    (monitor, client_b, chat_id)
}

/// Poll until the monitor's state for the chat satisfies `pred` (on a clone
/// of the state), returning that state.
async fn poll_monitor_state<F>(monitor: &ChatMonitor, chat_id: i64, what: &str, pred: F) -> ChatState
where
    F: Fn(&ChatState) -> bool,
{
    timeout(WAIT, async {
        loop {
            if let Some(state) = monitor.get_chat_state(chat_id).await {
                if pred(&state) {
                    return state;
                }
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("monitor state never satisfied: {what}"))
}

fn has_tag(state: &ChatState, tag: &str) -> bool {
    state.tags.iter().any(|t| t == tag)
}

fn has_message_with_content(state: &ChatState, content: &str) -> bool {
    state.messages.iter().any(|m| m.content == content)
}

/// Regression (sub-chats-improvements phase 5): a message-event refetch must
/// not resurrect a tag removed by a preceding `updateChat`. B swaps `t:1` →
/// `t:2` and immediately adds a message; once A's monitor state shows the new
/// message, its tags must be the fresh set.
#[tokio::test]
async fn refetch_after_tag_change_exposes_new_tags() {
    let (monitor, client_b, chat_id) = monitor_over_created_chat("tag freshness").await;

    // First tag lands via chatUpdated — this part worked even before the fix.
    client_b
        .update_chat(UpdateChatParams {
            chat_id,
            title: None,
            add_tags: vec!["t:1".to_string()],
            remove_tags: vec![],
        })
        .await
        .expect("updateChat (add t:1) failed");
    let tagged = poll_monitor_state(&monitor, chat_id, "tags containing t:1", |s| {
        has_tag(s, "t:1")
    })
    .await;
    assert!(has_tag(&tagged, "t:1"));

    // Swap tags and immediately add a message: the messageAdded-triggered
    // refetch must carry the fresh tags, not the pre-swap ones.
    client_b
        .update_chat(UpdateChatParams {
            chat_id,
            title: None,
            add_tags: vec!["t:2".to_string()],
            remove_tags: vec!["t:1".to_string()],
        })
        .await
        .expect("updateChat (swap t:1 → t:2) failed");
    client_b
        .add_message(AddMessageParams {
            chat_id,
            role: "user".to_string(),
            content: "after tag swap".to_string(),
            tool_call_id: None,
            reasoning_content: None,
            tags: vec![],
            is_finished: true,
            is_streaming: false,
        })
        .await
        .expect("addMessage failed");

    let state = poll_monitor_state(&monitor, chat_id, "message added after tag swap", |s| {
        has_message_with_content(s, "after tag swap")
    })
    .await;

    assert!(
        !has_tag(&state, "t:1"),
        "message-event refetch resurrected removed tag t:1 (tags: {:?})",
        state.tags
    );
    assert!(
        has_tag(&state, "t:2"),
        "fresh tag t:2 missing after refetch (tags: {:?})",
        state.tags
    );
}

/// Regression (sub-chats-improvements phase 6): a chat deleted between the
/// monitor's snapshot and `subscribe_to_all_chats` must not abort the
/// aggregate call — per-chat subscribe failures are logged and skipped. The
/// test is intentionally branch-tolerant: either the monitor's ChatDeleted
/// handler already dropped the chat (the subscribe loop never touches it) or
/// the subscribe fails CHAT_NOT_FOUND and is skipped — both orderings must
/// yield Ok, so do not "fix" this into a deterministic sleep; before the fix
/// the second branch aborted with `Err(Server { CHAT_NOT_FOUND })`.
#[tokio::test]
async fn subscribe_to_all_chats_survives_deleted_chat() {
    let (url, _server) = start_server().await;

    let client_b = ChatClient::connect(&url)
        .await
        .expect("driver client connect failed");
    client_b
        .register_plugin(RegisterPluginParams {
            plugin_id: "chat-monitor-test-b".to_string(),
        })
        .await
        .expect("driver client registration failed");
    let chat_c = client_b
        .create_chat(CreateChatParams {
            title: "doomed".to_string(),
            tags: vec![],
        })
        .await
        .expect("createChat failed")
        .chat_id;

    // The monitor is built AFTER C exists, so its initial snapshot includes
    // C — the delete below then races the snapshot's subscribe loop.
    let client_a = ChatClient::connect(&url)
        .await
        .expect("monitor client connect failed");
    client_a
        .register_plugin(RegisterPluginParams {
            plugin_id: "chat-monitor-test-a".to_string(),
        })
        .await
        .expect("monitor client registration failed");
    let monitor = client_a
        .create_chat_monitor()
        .await
        .expect("monitor creation failed");
    assert!(
        monitor.get_chat_state(chat_c).await.is_some(),
        "monitor snapshot must include the pre-existing chat"
    );

    // Delete, then subscribe immediately — no polling for the deletion
    // event first, so the CHAT_NOT_FOUND branch stays likely.
    client_b
        .delete_chat(DeleteChatParams { chat_id: chat_c })
        .await
        .expect("deleteChat failed");
    monitor
        .subscribe_to_all_chats()
        .await
        .expect("subscribe_to_all_chats must tolerate a vanished chat");

    // Post-condition: the monitor is still fully operational — chat D,
    // created via B, must still arrive through the chats-list subscription.
    let chat_d = client_b
        .create_chat(CreateChatParams {
            title: "aftermath".to_string(),
            tags: vec![],
        })
        .await
        .expect("createChat (D) failed")
        .chat_id;
    timeout(WAIT, async {
        loop {
            if monitor.get_chat_ids().await.contains(&chat_d) {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("monitor never learned about chat D after the deletion race");
    assert!(monitor.get_chat_ids().await.contains(&chat_d));
}

/// Regression (sub-chats-improvements phase 5): the `ChatState` handed to
/// `on_chat_state_change` — the sub-chat watcher's exact consumption path —
/// carries the fresh tags after a tag swap followed by a message add.
#[tokio::test]
async fn state_change_callback_carries_fresh_tags() {
    let (monitor, client_b, chat_id) = monitor_over_created_chat("callback tag freshness").await;

    let captured: Arc<Mutex<Vec<ChatState>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);
    monitor
        .on_chat_state_change(move |_chat_id, state| {
            sink.lock().unwrap().push(state);
        })
        .await;

    // Prime: add t:1 and converge on the callback delivering it, so the
    // swap below is observable.
    client_b
        .update_chat(UpdateChatParams {
            chat_id,
            title: None,
            add_tags: vec!["t:1".to_string()],
            remove_tags: vec![],
        })
        .await
        .expect("updateChat (add t:1) failed");
    timeout(WAIT, async {
        loop {
            if captured
                .lock()
                .unwrap()
                .iter()
                .any(|s| has_tag(s, "t:1"))
            {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("callback never delivered the t:1 state");

    client_b
        .update_chat(UpdateChatParams {
            chat_id,
            title: None,
            add_tags: vec!["t:2".to_string()],
            remove_tags: vec!["t:1".to_string()],
        })
        .await
        .expect("updateChat (swap t:1 → t:2) failed");
    client_b
        .add_message(AddMessageParams {
            chat_id,
            role: "user".to_string(),
            content: "fresh tags via callback".to_string(),
            tool_call_id: None,
            reasoning_content: None,
            tags: vec![],
            is_finished: true,
            is_streaming: false,
        })
        .await
        .expect("addMessage failed");

    // Converge on the LAST captured state containing the new message — the
    // watcher only ever looks at the newest state it was handed.
    let last = timeout(WAIT, async {
        loop {
            if let Some(state) = captured.lock().unwrap().last().cloned() {
                if has_message_with_content(&state, "fresh tags via callback") {
                    return state;
                }
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("callback never delivered the post-swap message state");

    assert!(
        !has_tag(&last, "t:1"),
        "callback state resurrected removed tag t:1 (tags: {:?})",
        last.tags
    );
    assert!(
        has_tag(&last, "t:2"),
        "callback state missing fresh tag t:2 (tags: {:?})",
        last.tags
    );
}

/// Accept one WebSocket connection then drop it — a deterministic
/// server-side connection loss. Returns the bound ws:// URL.
///
/// (The chat server's per-connection tasks are detached, so aborting a
/// real server does NOT close live sockets — a fake peer is the only way
/// to force a drop on demand.)
async fn dropping_ws_peer() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let _ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        // dropping _ws closes the connection
    });
    format!("ws://{addr}/")
}

/// Accept one WebSocket connection and hold it open without ever
/// responding — requests sent to it stay deterministically pending
/// forever. Returns the bound ws:// URL.
///
/// (A real chat server answers `listChats` within microseconds, so the
/// response would race the post-`close()` drain inside the read task's
/// `select!` — a never-responding peer keeps the request in flight until
/// the drain, which is exactly what the client-initiated-close test
/// asserts.)
async fn silent_ws_peer() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let _ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        // Park forever holding the connection open, never answering.
        std::future::pending::<()>().await
    });
    format!("ws://{addr}/")
}

/// Regression (sub-chats-improvements phase 7): a server-side connection
/// drop must resolve `wait_closed` — the plugin watchdog selects on it to
/// exit instead of sleeping forever as a zombie.
#[tokio::test]
async fn wait_closed_fires_when_peer_drops() {
    let url = dropping_ws_peer().await;
    let client = ChatClient::connect(&url)
        .await
        .expect("connect to dropping peer failed");

    timeout(WAIT, client.wait_closed())
        .await
        .expect("wait_closed never fired after the peer dropped the connection");
}

/// Regression (sub-chats-improvements phase 7): `close()` is client-side
/// connection loss — `wait_closed` resolves AND requests already in
/// flight fail with `ConnectionClosed` (the read task's every-exit drain).
#[tokio::test]
async fn close_is_client_initiated_connection_loss() {
    let url = silent_ws_peer().await;
    let client = ChatClient::connect(&url)
        .await
        .expect("connect to silent peer failed");

    // `join!` polls its futures in order: the first poll of `list_chats`
    // synchronously registers the pending request, and only then does the
    // second future call `close()` — so the request is deterministically
    // in flight when the read task tears the connection down.
    let (request_result, closed_result) = tokio::join!(
        client.list_chats(ListChatsParams { tags: vec![] }),
        async {
            client.close();
            timeout(WAIT, client.wait_closed()).await
        },
    );

    closed_result.expect("wait_closed never fired after client.close()");

    let err =
        request_result.expect_err("in-flight list_chats must fail once close() tears down");
    assert!(
        matches!(err, ClientError::ConnectionClosed),
        "expected ConnectionClosed, got: {err:?}"
    );
}
