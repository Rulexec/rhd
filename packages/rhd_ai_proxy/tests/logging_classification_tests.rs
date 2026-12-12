//! Integration tests for how logged requests are grouped into chats.
//!
//! Siblings: `logging_tests.rs`, `logging_failure_tests.rs`,
//! `logging_tools_tests.rs`.

mod logging_support;

use std::collections::HashMap;

use serde_json::json;

use logging_support::*;

#[tokio::test]
async fn groups_chat_continuations_under_same_chat() {
    let dir = temp_logging_dir("grouping");
    let addr = spawn_upstream(chat_json_router(chat_upstream())).await;
    let (port, db_path) =
        spawn_proxy(target_base(addr), HashMap::new(), dir.clone()).await;

    let first = json!({"model": "gpt-4o", "messages": [
        {"role": "system", "content": "s1"},
        {"role": "user", "content": "first"}
    ]});
    let continuation = json!({"model": "gpt-4o", "messages": [
        {"role": "system", "content": "s1"},
        {"role": "user", "content": "first"},
        {"role": "assistant", "content": "reply"},
        {"role": "user", "content": "second"}
    ]});
    let unrelated = json!({"model": "gpt-4o", "messages": [
        {"role": "system", "content": "s2"},
        {"role": "user", "content": "other"}
    ]});

    for body in [&first, &continuation, &unrelated, &first] {
        post_ok(port, body).await;
    }

    let conn = wait_for(&db_path, |conn| {
        scalar_i64(conn, "SELECT COUNT(*) FROM requests") == 4
            && scalar_i64(conn, "SELECT COUNT(*) FROM chats") == 2
    })
    .await;

    // Request order: first, continuation, unrelated, retry-of-first.
    let chat_ids = chat_ids_in_request_order(&conn);
    assert_eq!(chat_ids.len(), 4);
    assert_eq!(chat_ids[0], chat_ids[1]);
    assert_eq!(chat_ids[0], chat_ids[3]);
    assert_ne!(chat_ids[0], chat_ids[2]);

    let _ = std::fs::remove_dir_all(&dir);
}

/// `chat_id` of every request, oldest request first.
fn chat_ids_in_request_order(conn: &rusqlite::Connection) -> Vec<i64> {
    conn.prepare("SELECT chat_id FROM requests ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[tokio::test]
async fn subset_history_creates_separate_chat() {
    let dir = temp_logging_dir("subset");
    let addr = spawn_upstream(chat_json_router(chat_upstream())).await;
    let (port, db_path) = spawn_proxy(target_base(addr), HashMap::new(), dir.clone()).await;

    // Parent chat A: seed request, then a continuation that advances its frontier.
    let parent_seed = json!({"model": "gpt-4o", "messages": [
        {"role": "system", "content": "s1"},
        {"role": "user", "content": "first"}
    ]});
    let parent_next = json!({"model": "gpt-4o", "messages": [
        {"role": "system", "content": "s1"},
        {"role": "user", "content": "first"},
        {"role": "assistant", "content": "reply"},
        {"role": "user", "content": "second"}
    ]});
    // Sub-chat B spawned with a subset of A's messages plus its own task message.
    let sub_seed = json!({"model": "gpt-4o", "messages": [
        {"role": "system", "content": "s1"},
        {"role": "user", "content": "first"},
        {"role": "user", "content": "sub task"}
    ]});
    let sub_next = json!({"model": "gpt-4o", "messages": [
        {"role": "system", "content": "s1"},
        {"role": "user", "content": "first"},
        {"role": "user", "content": "sub task"},
        {"role": "assistant", "content": "sub reply"}
    ]});

    for body in [&parent_seed, &parent_next, &sub_seed, &sub_next] {
        post_ok(port, body).await;
    }

    let conn = wait_for(&db_path, |conn| {
        scalar_i64(conn, "SELECT COUNT(*) FROM requests") == 4
            && scalar_i64(conn, "SELECT COUNT(*) FROM chats") == 2
    })
    .await;

    // Request order: parent seed, parent continuation, sub seed, sub continuation.
    let chat_ids = chat_ids_in_request_order(&conn);
    assert_eq!(chat_ids.len(), 4);
    assert_eq!(chat_ids[0], chat_ids[1], "parent requests share a chat");
    assert_eq!(chat_ids[2], chat_ids[3], "sub-chat requests share a chat");
    assert_ne!(
        chat_ids[0], chat_ids[2],
        "the sub-chat must not be merged into the parent"
    );

    // Each chat has its own full message sequence (the sub-chat duplicated the seed
    // messages it was spawned with): four history rows plus one assembled response.
    for chat_id in [chat_ids[0], chat_ids[2]] {
        assert_eq!(message_count(&conn, chat_id, None), 5);
        assert_eq!(message_count(&conn, chat_id, Some("history")), 4);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Number of message rows of `chat_id`, or of those with `source` when given.
fn message_count(conn: &rusqlite::Connection, chat_id: i64, source: Option<&str>) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM messages
         WHERE chat_id = ?1 AND (?2 IS NULL OR source = ?2)",
        rusqlite::params![chat_id, source],
        |row| row.get(0),
    )
    .unwrap()
}

#[tokio::test]
async fn edited_history_forks_new_chat() {
    let dir = temp_logging_dir("edit_fork");
    let addr = spawn_upstream(chat_json_router(chat_upstream())).await;
    let (port, db_path) = spawn_proxy(target_base(addr), HashMap::new(), dir.clone()).await;

    let original = json!({"model": "gpt-4o", "messages": [
        {"role": "system", "content": "s1"},
        {"role": "user", "content": "original"}
    ]});
    let advanced = json!({"model": "gpt-4o", "messages": [
        {"role": "system", "content": "s1"},
        {"role": "user", "content": "original"},
        {"role": "user", "content": "more"}
    ]});
    let edited = json!({"model": "gpt-4o", "messages": [
        {"role": "system", "content": "s1"},
        {"role": "user", "content": "edited"}
    ]});

    for body in [&original, &advanced, &edited] {
        post_ok(port, body).await;
    }

    let conn = wait_for(&db_path, |conn| {
        scalar_i64(conn, "SELECT COUNT(*) FROM requests") == 3
            && scalar_i64(conn, "SELECT COUNT(*) FROM chats") == 2
    })
    .await;

    let chat_ids = chat_ids_in_request_order(&conn);
    assert_eq!(chat_ids[0], chat_ids[1]);
    assert_ne!(chat_ids[0], chat_ids[2]);

    let _ = std::fs::remove_dir_all(&dir);
}
