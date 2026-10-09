//! Regression test: the sub-chat plugin must acknowledge custom events.
//!
//! The plugin reacts to no custom events (yet), but it MUST ack them: senders
//! (e.g. `ai_completions:preRequest`, `ai_completions:preDrainQueue`) wait
//! for an ack from every registered plugin in their monitor snapshot, and a
//! silent plugin parks chats for the full 30 s timeout before erroring them —
//! which would also stall this plugin's own subchats.
//!
//! The first test below drives the exact production coordination primitive:
//! a sender connection emits a custom event and awaits acks via
//! `PluginsMonitor::wait_for_acks_except`.
//!
//! The other two pin the server behavior and startup ordering that the
//! subscribe-before-drain startup sequence relies on: a repeated ack of the
//! same event is idempotent success (re-stored, re-broadcast, still one
//! acknowledging plugin from the sender's set-based point of view), and a
//! plugin starting with one pending event plus one event sent the instant it
//! becomes visible acknowledges BOTH (before the reorder, the second event
//! could fall into the drain-before-subscribe gap and never be acked).

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rhd_chat_api::{
    AckCustomEventParams, RegisterPluginParams, SendCustomEventParams,
};
use rhd_chat_client::ChatClient;
use tokio::time::{sleep, timeout, Instant};

/// Start an ephemeral-port, in-memory chat server.
async fn start_test_server() -> u16 {
    let chat_config = rhd_chat_server::config::Config {
        host: "127.0.0.1".to_string(),
        port: 0,
        db_path: ":memory:".to_string(),
        clear_pending_acks: false,
    };
    let (port, _server_handle) = rhd_chat_server::server::start(chat_config)
        .await
        .expect("Failed to start chat server");
    port
}

/// The sub-chat plugin acknowledges live custom events, so an all-plugin
/// ack-wait (as used by ai_completions) completes instead of parking.
#[tokio::test]
async fn test_sub_chat_acks_live_custom_events() {
    let port = start_test_server().await;
    let url = format!("ws://127.0.0.1:{}/", port);

    // 1. Start the sub-chat plugin FIRST: the sender's PluginsMonitor snapshots
    //    the registered-plugin list at creation, so the plugin must already be
    //    registered to land in the expected-ack set.
    let plugin_url = url.clone();
    let plugin_handle = tokio::spawn(async move {
        rhd_plugin_sub_chat::plugin::run_plugin(&plugin_url, "rhd_plugin_sub_chat").await
    });
    sleep(Duration::from_millis(500)).await;
    assert!(
        !plugin_handle.is_finished(),
        "sub-chat plugin must keep running"
    );

    // 2. Connect as a sender plugin and wait until the sub-chat plugin is visible.
    let sender = ChatClient::connect(&url)
        .await
        .expect("sender connect failed");
    sender
        .register_plugin(RegisterPluginParams {
            plugin_id: "sender".to_string(),
        })
        .await
        .expect("sender register failed");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let plugins = sender
            .get_plugins(rhd_chat_api::GetPluginsParams {})
            .await
            .expect("getPlugins failed")
            .plugins;
        if plugins.iter().any(|p| p.plugin_id == "rhd_plugin_sub_chat") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "sub-chat plugin never became visible via getPlugins"
        );
        sleep(Duration::from_millis(50)).await;
    }

    // 3. Create the monitor AFTER the plugin registered (snapshot semantics),
    //    emit an event exactly like ai_completions does, and await acks.
    let monitor = sender
        .create_plugins_monitor()
        .await
        .expect("create_plugins_monitor failed");
    let event = sender
        .send_custom_event(SendCustomEventParams {
            event_name: "ai_completions:preRequest".to_string(),
            additional: Some(r#"{"triggerReason":"none"}"#.to_string()),
            chat_id: None,
            message_id: None,
            tool_call_id: None,
        })
        .await
        .expect("sendCustomEvent failed");

    // 4. The plugin must ack promptly; the short bound makes the old behavior
    //    (30 s sender timeout) fail this test.
    timeout(
        Duration::from_secs(5),
        monitor.wait_for_acks_except(&event.event_id, &["sender"], Duration::from_secs(4)),
    )
    .await
    .expect("sub-chat plugin never acknowledged the live custom event")
    .expect("sub-chat plugin never acknowledged the live custom event");

    plugin_handle.abort();
}

/// Observed `customEventAcknowledged` broadcasts: `(event_id, plugin_id)` pairs.
type AckLog = Arc<Mutex<Vec<(String, String)>>>;

/// Subscribe a connection to `customEventAcknowledged` broadcasts, recording
/// every `(event_id, acknowledging_plugin_id)` pair. Subscribing before any
/// ack can happen guarantees no broadcast is missed.
fn subscribe_ack_observer(sender: &ChatClient) -> AckLog {
    let acks: AckLog = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&acks);
    sender.on_custom_event_acknowledged(move |event| {
        let sink = Arc::clone(&sink);
        async move {
            sink.lock()
                .expect("ack log poisoned")
                .push((event.event_id.clone(), event.acknowledging_plugin_id.clone()));
        }
    });
    acks
}

/// Distinct acknowledging plugin ids observed for one event id.
fn acknowledging_plugins(acks: &AckLog, event_id: &str) -> HashSet<String> {
    acks.lock()
        .expect("ack log poisoned")
        .iter()
        .filter(|(id, _)| id == event_id)
        .map(|(_, plugin)| plugin.clone())
        .collect()
}

/// A repeated ack of the same event id is harmless — the server behavior the
/// subscribe-before-drain startup order relies on: an event delivered live
/// can still appear in the pending-acks snapshot and be acked again. Both raw
/// `ack_custom_event` calls must succeed, `customEventAcknowledged` must be
/// re-broadcast, and the sender still observes exactly one acknowledging
/// plugin (ack waiting is set-based).
#[tokio::test]
async fn test_repeat_ack_of_same_event_is_harmless() {
    let port = start_test_server().await;
    let url = format!("ws://127.0.0.1:{}/", port);

    // 1. Sender emits the event; a second registered plugin acks it twice.
    let sender = ChatClient::connect(&url)
        .await
        .expect("sender connect failed");
    sender
        .register_plugin(RegisterPluginParams {
            plugin_id: "sender".to_string(),
        })
        .await
        .expect("sender register failed");

    let acker = ChatClient::connect(&url)
        .await
        .expect("acker connect failed");
    acker
        .register_plugin(RegisterPluginParams {
            plugin_id: "acker".to_string(),
        })
        .await
        .expect("acker register failed");

    let acks = subscribe_ack_observer(&sender);

    let event = sender
        .send_custom_event(SendCustomEventParams {
            event_name: "ai_completions:preRequest".to_string(),
            additional: Some(r#"{"triggerReason":"none"}"#.to_string()),
            chat_id: None,
            message_id: None,
            tool_call_id: None,
        })
        .await
        .expect("sendCustomEvent failed");

    // 2. Ack the same event id twice; both calls must return success.
    for attempt in ["first", "repeat"] {
        acker
            .ack_custom_event(AckCustomEventParams {
                event_id: event.event_id.clone(),
                is_rejected: None,
            })
            .await
            .unwrap_or_else(|e| panic!("{attempt} ack failed: {e}"));
    }

    // 3. Both acks re-broadcast customEventAcknowledged to the sender.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let broadcast_count = acks
            .lock()
            .expect("ack log poisoned")
            .iter()
            .filter(|(id, _)| *id == event.event_id)
            .count();
        if broadcast_count >= 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "repeat ack never re-broadcast customEventAcknowledged"
        );
        sleep(Duration::from_millis(50)).await;
    }

    // 4. Set-based waiting: still exactly one acknowledging plugin observed.
    let observed = acknowledging_plugins(&acks, &event.event_id);
    let expected: HashSet<String> = ["acker".to_string()].into_iter().collect();
    assert_eq!(observed, expected);
}

/// Startup-order regression guard: the live `on_custom_event` subscription
/// must be registered BEFORE the `getPendingAcks` drain. Event #1 is already
/// pending when the plugin starts; event #2 is sent the moment the plugin
/// becomes visible via `getPlugins` — i.e. right into the old
/// drain-before-subscribe window. Before the reorder, event #2 could be in
/// neither the pending snapshot nor the live subscription and never be acked;
/// after the reorder both events must be acknowledged.
#[tokio::test]
async fn test_startup_acknowledges_pending_and_window_events() {
    let port = start_test_server().await;
    let url = format!("ws://127.0.0.1:{}/", port);

    // 1. Sender connects first and observes every customEventAcknowledged
    //    broadcast from here on (so no plugin ack can be missed).
    let sender = ChatClient::connect(&url)
        .await
        .expect("sender connect failed");
    sender
        .register_plugin(RegisterPluginParams {
            plugin_id: "sender".to_string(),
        })
        .await
        .expect("sender register failed");

    let acks = subscribe_ack_observer(&sender);

    // 2. One event already pending for the not-yet-started plugin.
    let event1 = sender
        .send_custom_event(SendCustomEventParams {
            event_name: "ai_completions:preRequest".to_string(),
            additional: Some(r#"{"triggerReason":"none"}"#.to_string()),
            chat_id: None,
            message_id: None,
            tool_call_id: None,
        })
        .await
        .expect("sendCustomEvent failed");

    // 3. Start the plugin; poll getPlugins for visibility, then IMMEDIATELY
    //    send the second event — it targets exactly the old gap between
    //    registration and the live subscription.
    let plugin_url = url.clone();
    let plugin_handle = tokio::spawn(async move {
        rhd_plugin_sub_chat::plugin::run_plugin(&plugin_url, "rhd_plugin_sub_chat").await
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let plugins = sender
            .get_plugins(rhd_chat_api::GetPluginsParams {})
            .await
            .expect("getPlugins failed")
            .plugins;
        if plugins
            .iter()
            .any(|p| p.plugin_id == "rhd_plugin_sub_chat")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "sub-chat plugin never became visible via getPlugins"
        );
        sleep(Duration::from_millis(50)).await;
    }

    let event2 = sender
        .send_custom_event(SendCustomEventParams {
            event_name: "ai_completions:preRequest".to_string(),
            additional: Some(r#"{"triggerReason":"queuedMessages"}"#.to_string()),
            chat_id: None,
            message_id: None,
            tool_call_id: None,
        })
        .await
        .expect("sendCustomEvent failed");

    // 4. BOTH events must be acked by the plugin: the pending one (via the
    //    drain) and the window one (via the live subscription — or the drain
    //    again, which is the harmless double-ack case).
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let e1 = acknowledging_plugins(&acks, &event1.event_id);
        let e2 = acknowledging_plugins(&acks, &event2.event_id);
        if e1.contains("rhd_plugin_sub_chat") && e2.contains("rhd_plugin_sub_chat") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "startup must acknowledge both the pending event and the one sent \
             immediately after registration (pending acked: {}, window acked: {})",
            e1.contains("rhd_plugin_sub_chat"),
            e2.contains("rhd_plugin_sub_chat"),
        );
        sleep(Duration::from_millis(50)).await;
    }

    assert!(
        !plugin_handle.is_finished(),
        "sub-chat plugin must keep running"
    );
    plugin_handle.abort();
}
