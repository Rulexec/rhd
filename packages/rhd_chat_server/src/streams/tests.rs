//! Tests for `StreamManager`: accumulation, per-connection subscription
//! bookkeeping (replace/unsubscribe/remove_connection), and sequence numbers.

use super::*;

/// Helper: drain the next message and return it, failing if none arrives.
async fn next_message(receiver: &mut mpsc::UnboundedReceiver<StreamMessage>) -> StreamMessage {
    receiver.recv().await.expect("expected a stream message")
}

#[tokio::test]
async fn test_stream_push_and_subscribe() {
    let manager = StreamManager::new();
    let chat_id = 1;

    // Push reasoning delta (no subscribers yet)
    manager
        .push(chat_id, Some("Thinking...".to_string()), None, None)
        .await;

    // Push content delta
    manager
        .push(chat_id, None, Some("Hello".to_string()), None)
        .await;

    // Subscribe and get snapshot
    let (snapshot, mut receiver) = manager.subscribe_and_get(chat_id, "conn-1").await;

    assert_eq!(snapshot.chat_id, chat_id);
    assert_eq!(snapshot.reasoning_content, "Thinking...");
    assert_eq!(snapshot.content, "Hello");
    assert!(!snapshot.is_finished);
    assert_eq!(snapshot.seq, 2);

    // Push more content
    manager
        .push(chat_id, None, Some(" World".to_string()), None)
        .await;

    // Receiver should get the new chunk with the next sequence number
    let message = next_message(&mut receiver).await;
    assert_eq!(message.seq, 3);
    match message.chunk {
        StreamChunk::ContentDelta { content } => {
            assert_eq!(content, " World");
        }
        _ => panic!("Expected ContentDelta chunk"),
    }
}

#[tokio::test]
async fn test_stream_finish() {
    let manager = StreamManager::new();
    let chat_id = 1;

    // Create stream and push content
    manager
        .push(chat_id, None, Some("Hello".to_string()), None)
        .await;

    // Subscribe to get receiver
    let (_snapshot, mut old_receiver) = manager.subscribe_and_get(chat_id, "conn-1").await;

    // Finish the stream
    let final_snapshot = manager.finish(chat_id).await;

    assert_eq!(final_snapshot.content, "Hello");
    assert!(final_snapshot.is_finished);
    assert_eq!(final_snapshot.seq, 1);

    // Receiver should get Finished stamped with the final sequence number
    let message = next_message(&mut old_receiver).await;
    assert!(matches!(message.chunk, StreamChunk::Finished));
    assert_eq!(message.seq, 1);

    // After finish, stream is removed. Subsequent push creates a new stream.
    manager
        .push(chat_id, None, Some(" More".to_string()), None)
        .await;

    // New subscribe should get the new stream's content and restarted seq
    let (snapshot, mut new_receiver) = manager.subscribe_and_get(chat_id, "conn-1").await;
    assert_eq!(snapshot.content, " More");
    assert!(!snapshot.is_finished); // New stream is not finished
    assert_eq!(snapshot.seq, 1);

    // The new subscription delivers the next chunk of the new stream
    manager
        .push(chat_id, None, Some("!".to_string()), None)
        .await;
    let message = next_message(&mut new_receiver).await;
    assert_eq!(message.seq, 2);
}

#[tokio::test]
async fn test_stream_subscribe_after_finish() {
    let manager = StreamManager::new();
    let chat_id = 1;

    // Create and finish stream
    manager
        .push(chat_id, None, Some("Hello".to_string()), None)
        .await;
    manager.finish(chat_id).await;

    // Subscribe after finish - creates a new stream (not finished)
    let (snapshot, _receiver) = manager.subscribe_and_get(chat_id, "conn-1").await;

    assert_eq!(snapshot.content, "");
    assert!(!snapshot.is_finished); // New stream is not finished
    assert_eq!(snapshot.seq, 0);
}

#[tokio::test]
async fn test_stream_multiple_subscribers() {
    let manager = StreamManager::new();
    let chat_id = 1;

    // Two subscribers on different connections
    let (_snapshot1, mut receiver1) = manager.subscribe_and_get(chat_id, "conn-1").await;
    let (_snapshot2, mut receiver2) = manager.subscribe_and_get(chat_id, "conn-2").await;

    // Push content
    manager
        .push(chat_id, None, Some("Hello".to_string()), None)
        .await;

    // Both receivers should get the chunk with the same sequence number
    let message1 = next_message(&mut receiver1).await;
    let message2 = next_message(&mut receiver2).await;
    assert_eq!(message1.seq, 1);
    assert_eq!(message2.seq, 1);

    match message1.chunk {
        StreamChunk::ContentDelta { content } => {
            assert_eq!(content, "Hello");
        }
        _ => panic!("Expected ContentDelta chunk"),
    }
    match message2.chunk {
        StreamChunk::ContentDelta { content } => {
            assert_eq!(content, "Hello");
        }
        _ => panic!("Expected ContentDelta chunk"),
    }
}

#[tokio::test]
async fn test_stream_resubscribe_replaces_previous_subscription() {
    let manager = StreamManager::new();
    let chat_id = 1;

    // First subscription from conn-1
    let (_snapshot1, mut old_receiver) = manager.subscribe_and_get(chat_id, "conn-1").await;

    // Push one chunk to the old subscription
    manager
        .push(chat_id, None, Some("first".to_string()), None)
        .await;
    let message = next_message(&mut old_receiver).await;
    assert_eq!(message.seq, 1);

    // Re-subscribe from the same connection
    let (snapshot2, mut new_receiver) = manager.subscribe_and_get(chat_id, "conn-1").await;
    assert_eq!(snapshot2.seq, 1); // snapshot reflects the push above

    // Old channel is closed: replacing the subscriber dropped its sender
    assert!(old_receiver.recv().await.is_none());

    // Further pushes deliver exactly one copy, to the new receiver only
    manager
        .push(chat_id, None, Some("second".to_string()), None)
        .await;
    let message = next_message(&mut new_receiver).await;
    assert_eq!(message.seq, 2);
    match message.chunk {
        StreamChunk::ContentDelta { content } => {
            assert_eq!(content, "second");
        }
        _ => panic!("Expected ContentDelta chunk"),
    }
}

#[tokio::test]
async fn test_stream_unsubscribe_stops_delivery() {
    let manager = StreamManager::new();
    let chat_id = 1;

    let (_snapshot, mut receiver) = manager.subscribe_and_get(chat_id, "conn-1").await;

    // Unsubscribe closes the channel
    manager.unsubscribe(chat_id, "conn-1").await;
    assert!(receiver.recv().await.is_none());

    // Pushes no longer deliver to the unsubscribed connection
    manager
        .push(chat_id, None, Some("ignored".to_string()), None)
        .await;
    assert!(receiver.recv().await.is_none());

    // Unsubscribe is idempotent and leaves other connections intact
    manager.unsubscribe(chat_id, "conn-1").await;
    let (_snapshot2, mut receiver2) = manager.subscribe_and_get(chat_id, "conn-2").await;
    manager
        .push(chat_id, None, Some("delivered".to_string()), None)
        .await;
    let message = next_message(&mut receiver2).await;
    assert_eq!(message.seq, 2);
}

#[tokio::test]
async fn test_stream_remove_connection_removes_from_all_streams() {
    let manager = StreamManager::new();

    let (_snapshot_a, mut receiver_a) = manager.subscribe_and_get(1, "conn-1").await;
    let (_snapshot_b, mut receiver_b) = manager.subscribe_and_get(2, "conn-1").await;
    let (_snapshot_c, mut receiver_c) = manager.subscribe_and_get(2, "conn-2").await;

    manager.remove_connection("conn-1").await;

    // conn-1 channels closed for both chats
    assert!(receiver_a.recv().await.is_none());
    assert!(receiver_b.recv().await.is_none());

    // conn-2 still subscribed to chat 2
    manager
        .push(2, None, Some("still here".to_string()), None)
        .await;
    let message = next_message(&mut receiver_c).await;
    assert_eq!(message.seq, 1);
}

#[tokio::test]
async fn test_stream_seq_increments_per_chunk() {
    let manager = StreamManager::new();
    let chat_id = 1;

    let (_snapshot, mut receiver) = manager.subscribe_and_get(chat_id, "conn-1").await;

    manager
        .push(chat_id, Some("think".to_string()), None, None)
        .await;
    manager
        .push(chat_id, None, Some("Hello".to_string()), None)
        .await;
    manager
        .push(chat_id, None, Some(" world".to_string()), None)
        .await;

    let mut seen = Vec::new();
    for _ in 0..3 {
        let message = next_message(&mut receiver).await;
        seen.push(message.seq);
    }
    assert_eq!(seen, vec![1, 2, 3]);
}

#[tokio::test]
async fn test_stream_nonexistent_chat() {
    let manager = StreamManager::new();
    let chat_id = 999;

    // Subscribe to non-existent chat
    let (snapshot, mut receiver) = manager.subscribe_and_get(chat_id, "conn-1").await;

    assert_eq!(snapshot.chat_id, chat_id);
    assert_eq!(snapshot.content, "");
    assert!(!snapshot.is_finished); // Stream created but not finished
    assert_eq!(snapshot.seq, 0);

    // Finish non-existent chat (should not panic)
    let finish_snapshot = manager.finish(chat_id).await;
    assert!(finish_snapshot.is_finished);
    assert_eq!(finish_snapshot.content, "");
    assert_eq!(finish_snapshot.seq, 0);

    // Receiver should get Finished
    let message = next_message(&mut receiver).await;
    assert!(matches!(message.chunk, StreamChunk::Finished));
}

#[tokio::test]
async fn test_stream_tool_calls_merge() {
    let manager = StreamManager::new();
    let chat_id = 1;

    // Push initial tool call
    let tool_call1 = StreamToolCallDelta {
        index: 0,
        id: "tool1".to_string(),
        name: "search".to_string(),
        arguments: "{\"query\":".to_string(),
    };
    manager
        .push(chat_id, None, None, Some(vec![tool_call1]))
        .await;

    // Push more arguments to same tool call (same index)
    let tool_call2 = StreamToolCallDelta {
        index: 0,
        id: "tool1".to_string(),
        name: "search".to_string(),
        arguments: "\"test\"}".to_string(),
    };
    manager
        .push(chat_id, None, None, Some(vec![tool_call2]))
        .await;

    // Subscribe and check merged arguments
    let (snapshot, _receiver) = manager.subscribe_and_get(chat_id, "conn-1").await;

    assert_eq!(snapshot.tool_calls.len(), 1);
    assert_eq!(snapshot.tool_calls[0].id, "tool1");
    assert_eq!(
        snapshot.tool_calls[0].arguments,
        "{\"query\":\"test\"}"
    );
    assert_eq!(snapshot.seq, 2);
}

#[tokio::test]
async fn test_stream_is_active() {
    let manager = StreamManager::new();
    let chat_id = 1;

    // Initially not active
    assert!(!manager.is_active(chat_id).await);

    // Push to create stream
    manager
        .push(chat_id, None, Some("Hello".to_string()), None)
        .await;

    // Now active
    assert!(manager.is_active(chat_id).await);

    // Finish stream
    manager.finish(chat_id).await;

    // No longer active
    assert!(!manager.is_active(chat_id).await);
}
