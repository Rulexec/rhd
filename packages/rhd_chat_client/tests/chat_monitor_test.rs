//! Integration tests for `ChatMonitor` (the crate's first `tests/` suite —
//! created in sub-chats-improvements phase 4 for the `on_chat_removed`
//! callback; phases 5–7 of that milestone extend this file with tag
//! freshness, subscription tolerance, and connection-loss coverage).
//!
//! Conventions per the e2e rules in memory/development.md: convergence via
//! polling loops inside a `timeout` bound, never fixed sleeps.

use std::time::Duration;

use rhd_chat_api::{CreateChatParams, DeleteChatParams, RegisterPluginParams};
use rhd_chat_client::ChatClient;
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
