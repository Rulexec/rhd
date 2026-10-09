//! Integration tests: the Phase 4 sync answer path — completion watcher.
//!
//! Chat server + this plugin's code only — no ai_completions, no mock AI.
//! Subchat completion is driven synthetically: spawn via `handle_spawn`
//! (async=false), clear the seed queue (mirroring what `ai_completions`
//! drains in production), then append messages so the `ChatMonitor` hook
//! evaluates the predicate on real state-change events. Shared harness from
//! `tests/common`; the sync-spawn fixtures specific to this path from
//! `common::sync_spawn`. The duplicate-event and multi-waiter broadcast
//! scenarios live in `sync_spawn_broadcast_test.rs`.

mod common;

use common::sync_spawn::{sync_spawn, wait_monitor_state};
use common::{
    add_finished_message, create_chat, drain_queue, get_chat, settle, setup, tool_answers,
    wait_for_answers,
};
use rhd_chat_api::{
    AddQueueMessageParams, CreateChatParams, FunctionCall, GetQueueMessagesParams, ListChatsParams,
    ToolCall,
};
use rhd_plugin_sub_chat::{handler, tags};

/// Plan scenarios 1–3: the sync call parks after spawn; intermediate states
/// (no messages, last=user) keep it unanswered; the first finished assistant
/// message answers it byte-identically and consumes the waiter.
#[tokio::test]
async fn sync_spawn_parks_then_completion_answers_verbatim() {
    let env = setup().await;
    let chat_a = create_chat(&env.client, "caller", vec![]).await;

    // Park: after converge + register, A's call must stay unanswered.
    let chat_b = sync_spawn(&env, chat_a, "call_sync_1", "sync task").await;
    assert!(
        env.watcher.watched_ids().await.contains(&chat_b),
        "the sync call must register a waiter on B"
    );
    assert!(
        tool_answers(&env.client, chat_a, "call_sync_1")
            .await
            .is_empty(),
        "scenario 1: sync call stays unanswered right after spawn"
    );

    // Negative state 1 (plan step 2's precondition): queue drained, but no
    // messages at all → predicate false.
    drain_queue(&env.client, chat_b).await;
    wait_monitor_state(&env.monitor, chat_b, "empty queue", |s| {
        s.queued_messages_count == 0 && s.messages.is_empty()
    })
    .await;
    settle().await;
    assert!(
        tool_answers(&env.client, chat_a, "call_sync_1")
            .await
            .is_empty(),
        "empty history must not complete the subchat"
    );

    // Negative state 2 (plan scenario 3): last message is user → predicate false.
    add_finished_message(&env.client, chat_b, "user", "intermediate").await;
    wait_monitor_state(&env.monitor, chat_b, "user message last", |s| {
        s.messages.last().is_some_and(|m| m.role == "user")
    })
    .await;
    settle().await;
    assert!(
        tool_answers(&env.client, chat_a, "call_sync_1")
            .await
            .is_empty(),
        "a trailing user message must not complete the subchat"
    );

    // Plan scenario 2: finished assistant message → hook fires → A answered
    // with the content byte-identical.
    add_finished_message(&env.client, chat_b, "assistant", "SUBCHAT FINAL ANSWER").await;
    wait_for_answers(&env.client, chat_a, &["call_sync_1"]).await;
    let answers = tool_answers(&env.client, chat_a, "call_sync_1").await;
    assert_eq!(answers.len(), 1, "exactly one answer");
    assert_eq!(answers[0].role, "tool");
    assert_eq!(answers[0].content, "SUBCHAT FINAL ANSWER");
    assert!(
        !env.watcher.watched_ids().await.contains(&chat_b),
        "waiters must be consumed by the drain (take-before-answer)"
    );
}

/// Pathological duplicate link tags (two plugin instances racing, or a manual
/// tag copy): converge must reuse the **lowest-id** chat — the same policy as
/// recovery's link index — never create a third, complete and activate only
/// the converged chat's queue, and leave the ignored duplicate untouched
/// while the sync call parks on the converged chat.
#[tokio::test]
async fn duplicate_link_tags_converge_on_lowest_id() {
    let env = setup().await;
    let chat_a = create_chat(&env.client, "caller", vec![]).await;

    // Two paused chats share the `tcDup` link tag; only the lower id carries
    // a correct partial seed queue (the first of the two planned messages).
    let link = tags::call_tag("tcDup");
    let dup_tags = |link: &str| {
        vec![
            tags::parent_tag(chat_a),
            tags::root_tag(chat_a),
            link.to_string(),
            tags::PAUSED_TAG.to_string(),
        ]
    };
    let low = env
        .client
        .create_chat(CreateChatParams {
            title: "dup low".to_string(),
            tags: dup_tags(&link),
        })
        .await
        .expect("create low duplicate failed")
        .chat_id;
    let high = env
        .client
        .create_chat(CreateChatParams {
            title: "dup high".to_string(),
            tags: dup_tags(&link),
        })
        .await
        .expect("create high duplicate failed")
        .chat_id;
    assert!(
        low < high,
        "creation order must give the converging chat the lower id"
    );
    env.client
        .add_queue_message(AddQueueMessageParams {
            chat_id: low,
            role: "system".to_string(),
            content: "ctx".to_string(),
            tool_call_id: None,
            reasoning_content: None,
            tags: vec![],
            before_message_id: None,
        })
        .await
        .expect("seed partial queue failed");

    // Sync plan matching the partial queue: the system prefix is already
    // queued, the user suffix is missing.
    let arguments = r#"{"messages":[{"role":"system","content":"ctx"},{"role":"user","content":"dup task"}]}"#;
    handler::handle_spawn(
        env.ctx.clone(),
        chat_a,
        ToolCall {
            id: "tcDup".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "rhd_sub_chat".to_string(),
                arguments: arguments.to_string(),
            },
            tags: vec![],
        },
    )
    .await;

    // No third chat: the link tag still matches exactly the two duplicates.
    let matches: Vec<_> = env
        .client
        .list_chats(ListChatsParams {
            tags: vec![link.clone()],
        })
        .await
        .expect("listChats failed")
        .chats
        .into_iter()
        .filter(|c| c.tags.contains(&link))
        .collect();
    assert_eq!(matches.len(), 2, "converge must not create a third subchat");

    // The lowest-id chat converged: `paused` removed, queue completed in order.
    let low_chat = get_chat(&env.client, low).await;
    assert!(
        !low_chat.chat.tags.iter().any(|t| t == tags::PAUSED_TAG),
        "the converged duplicate must be activated"
    );
    let queue = env
        .client
        .get_queue_messages(GetQueueMessagesParams { chat_id: low })
        .await
        .expect("getQueueMessages failed")
        .messages;
    assert_eq!(queue.len(), 2, "queue must be completed to the full plan");
    assert_eq!(
        (queue[0].role.as_str(), queue[0].content.as_str()),
        ("system", "ctx"),
        "seed order must be preserved"
    );
    assert_eq!(
        (queue[1].role.as_str(), queue[1].content.as_str()),
        ("user", "dup task"),
        "the missing suffix must be appended"
    );

    // The higher-id duplicate is untouched: still `paused`, queue still empty.
    let high_chat = get_chat(&env.client, high).await;
    assert!(
        high_chat.chat.tags.iter().any(|t| t == tags::PAUSED_TAG),
        "the ignored duplicate must keep its paused tag"
    );
    let high_queue = env
        .client
        .get_queue_messages(GetQueueMessagesParams { chat_id: high })
        .await
        .expect("getQueueMessages failed")
        .messages;
    assert!(
        high_queue.is_empty(),
        "the ignored duplicate's queue must stay empty"
    );

    // The sync call stays parked on the converged chat: unanswered in A and
    // a waiter registered on the lowest-id subchat.
    settle().await;
    assert!(
        tool_answers(&env.client, chat_a, "tcDup")
            .await
            .is_empty(),
        "the sync call must stay parked"
    );
    assert!(
        env.watcher.watched_ids().await.contains(&low),
        "the waiter must sit on the converged lowest-id subchat"
    );
}
