//! Stream operation handlers.

use serde_json::Value;

use rhd_chat_api::methods::{
    StreamFinishParams, StreamFinishResult, StreamPushParams, StreamPushResult,
    StreamSubscribeParams, StreamSubscribeResult, StreamUnsubscribeParams,
    StreamUnsubscribeResult,
};
use rhd_chat_api::protocol::{Event, Response};
use rhd_chat_api::ErrorResponse;

use crate::error::ServerError;
use crate::streams::{SharedStreamManager, StreamChunk};
use crate::subscriptions::SharedSubscriptionManager;

/// Handle `streamPush` request.
pub async fn stream_push(
    params: Value,
    request_id: &str,
    stream_manager: &SharedStreamManager,
    _subscription_manager: &SharedSubscriptionManager,
    chat_id: i64,
) -> Result<Value, ServerError> {
    let params: StreamPushParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(e) => {
            return Ok(serde_json::to_value(ErrorResponse::invalid_request(
                request_id,
                format!("Invalid params: {}", e),
            ))?);
        }
    };

    // Extract fields before moving into push
    let reasoning_content = params.reasoning_content.clone();
    let content = params.content.clone();

    // Convert tool call deltas (they're already the same type now)
    let tool_calls_delta = params.tool_calls;

    // Push to stream
    stream_manager
        .push(chat_id, reasoning_content, content, tool_calls_delta)
        .await;

    // Note: streamChunk events are delivered via the spawned task in stream_subscribe,
    // not via broadcast_to_chat, to avoid duplicate delivery to subscribers.

    let result = StreamPushResult { success: true };
    Ok(serde_json::to_value(Response::success(request_id, serde_json::to_value(result)?))?)
}

/// Handle `streamSubscribe` request.
///
/// Replaces any previous stream subscription held by this connection for the
/// chat (the StreamManager drops the old subscriber, closing the old
/// forwarding channel), then spawns a task forwarding future chunks to the
/// connection. The task exits when the stream finishes, the connection
/// unsubscribes, or the connection is gone.
pub async fn stream_subscribe(
    params: Value,
    request_id: &str,
    connection_id: &str,
    stream_manager: &SharedStreamManager,
    subscription_manager: &SharedSubscriptionManager,
) -> Result<Value, ServerError> {
    let params: StreamSubscribeParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(e) => {
            return Ok(serde_json::to_value(ErrorResponse::invalid_request(
                request_id,
                format!("Invalid params: {}", e),
            ))?);
        }
    };

    let (snapshot, mut receiver) =
        stream_manager
            .subscribe_and_get(params.chat_id, connection_id)
            .await;

    // Spawn task to forward stream chunks to the connection
    let sub_manager = subscription_manager.clone();
    let conn_id = connection_id.to_string();
    let chat_id = params.chat_id;
    tokio::spawn(async move {
        while let Some(message) = receiver.recv().await {
            let seq = message.seq;
            let is_finished = matches!(message.chunk, StreamChunk::Finished);
            let event = match message.chunk {
                StreamChunk::ReasoningDelta { content } => Event::new(
                    "streamChunk",
                    serde_json::json!({
                        "chatId": chat_id,
                        "seq": seq,
                        "type": "reasoningDelta",
                        "content": content,
                    }),
                ),
                StreamChunk::ContentDelta { content } => Event::new(
                    "streamChunk",
                    serde_json::json!({
                        "chatId": chat_id,
                        "seq": seq,
                        "type": "contentDelta",
                        "content": content,
                    }),
                ),
                StreamChunk::ToolCallDelta { tool_calls } => Event::new(
                    "streamChunk",
                    serde_json::json!({
                        "chatId": chat_id,
                        "seq": seq,
                        "type": "toolCallDelta",
                        "toolCalls": tool_calls,
                    }),
                ),
                StreamChunk::Finished => Event::new(
                    "streamFinished",
                    serde_json::json!({ "chatId": chat_id, "seq": seq }),
                ),
            };
            let manager = sub_manager.read().await;
            let delivered = manager.send_to_connection(&conn_id, event);
            if is_finished || !delivered {
                // Finished terminates the stream; a failed send means the
                // connection is gone. Either way, stop forwarding.
                break;
            }
        }
    });

    let result = StreamSubscribeResult {
        reasoning_content: snapshot.reasoning_content,
        content: snapshot.content,
        tool_calls: snapshot.tool_calls,
        is_finished: snapshot.is_finished,
        seq: snapshot.seq,
    };
    Ok(serde_json::to_value(Response::success(request_id, serde_json::to_value(result)?))?)
}

/// Handle `streamUnsubscribe` request.
///
/// Removes the connection's subscription from the chat's stream; its
/// forwarding task exits because the channel closes. Idempotent.
pub async fn stream_unsubscribe(
    params: Value,
    request_id: &str,
    connection_id: &str,
    stream_manager: &SharedStreamManager,
) -> Result<Value, ServerError> {
    let params: StreamUnsubscribeParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(e) => {
            return Ok(serde_json::to_value(ErrorResponse::invalid_request(
                request_id,
                format!("Invalid params: {}", e),
            ))?);
        }
    };

    stream_manager
        .unsubscribe(params.chat_id, connection_id)
        .await;

    let result = StreamUnsubscribeResult { success: true };
    Ok(serde_json::to_value(Response::success(request_id, serde_json::to_value(result)?))?)
}

/// Handle `streamFinish` request.
pub async fn stream_finish(
    params: Value,
    request_id: &str,
    stream_manager: &SharedStreamManager,
    _subscription_manager: &SharedSubscriptionManager,
    chat_id: i64,
) -> Result<Value, ServerError> {
    let _params: StreamFinishParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(e) => {
            return Ok(serde_json::to_value(ErrorResponse::invalid_request(
                request_id,
                format!("Invalid params: {}", e),
            ))?);
        }
    };

    let _snapshot = stream_manager.finish(chat_id).await;

    // Note: streamFinished event is delivered via the spawned task in stream_subscribe,
    // not via broadcast_to_chat, to avoid duplicate delivery to subscribers.

    let result = StreamFinishResult { success: true };
    Ok(serde_json::to_value(Response::success(request_id, serde_json::to_value(result)?))?)
}
