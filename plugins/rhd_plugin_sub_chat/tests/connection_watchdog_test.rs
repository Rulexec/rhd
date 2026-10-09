//! Connection-loss watchdog tests (sub-chats-improvements phase 7).
//!
//! Before the watchdog, the plugin's keep-alive loop slept forever: after
//! a connection drop the plugin was a silent zombie — parked waiters never
//! drained, tool calls never answered, process still looking healthy.
//! `keep_alive_until_closed` selects on `ChatClient::wait_closed`, so a
//! dropped connection must surface as `PluginError::ConnectionLost`
//! (fail-fast: the process exits, `rhd start` stops the whole child set).
//!
//! No chat server needed: a fake peer that accepts one WebSocket
//! connection and drops it is a deterministic connection loss (the chat
//! server's per-connection tasks are detached — aborting a real server
//! would NOT close live sockets).

use std::time::Duration;

use rhd_chat_client::ChatClient;
use rhd_plugin_sub_chat::plugin::{keep_alive_until_closed, PluginError};
use tokio::time::timeout;

/// Poll bound for the watchdog assertion.
const WAIT: Duration = Duration::from_secs(10);

/// Accept one WebSocket connection then drop it — a deterministic
/// server-side connection loss. Returns the bound ws:// URL.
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

/// The keep-alive loop must return `ConnectionLost` when the connection
/// drops — before the fix it slept through the loss forever (this test
/// would time out).
#[tokio::test]
async fn keep_alive_returns_connection_lost_on_drop() {
    let url = dropping_ws_peer().await;
    let client = ChatClient::connect(&url)
        .await
        .expect("connect to dropping peer failed");

    let err = timeout(WAIT, keep_alive_until_closed(&client))
        .await
        .expect("keep_alive never returned — watchdog did not fire on connection loss");

    assert!(
        matches!(err, PluginError::ConnectionLost),
        "expected ConnectionLost, got: {err:?}"
    );
}
