//! Stream management for real-time chat streaming.
//!
//! This module provides the `StreamManager` which holds active stream state per chat,
//! supports push/subscribe/finish operations, and delivers stream chunks to
//! subscribers. Subscribers are tracked per connection: a repeated
//! `subscribe_and_get` from the same connection replaces its previous
//! subscription instead of adding a duplicate delivery path.

use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, RwLock};

// Re-export StreamToolCallDelta from API for convenience
pub use rhd_chat_api::methods::stream_push::StreamToolCallDelta;

/// A chunk of streaming content sent to subscribers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(tag = "type")]
pub enum StreamChunk {
    /// New reasoning/thinking content delta.
    ReasoningDelta { content: String },
    /// New main content delta.
    ContentDelta { content: String },
    /// Tool call delta (accumulated during streaming).
    ToolCallDelta { tool_calls: Vec<StreamToolCallDelta> },
    /// Stream has finished. No more chunks will be sent.
    Finished,
}

/// A message delivered to a stream subscriber: the chunk plus its sequence
/// number within the stream.
///
/// Sequence numbers start at 1 for the first chunk of a stream and increase
/// by exactly one per chunk. `Finished` carries the sequence number of the
/// last chunk. A new stream (created after `finish`) restarts at 1.
#[derive(Debug, Clone)]
pub struct StreamMessage {
    pub seq: u64,
    pub chunk: StreamChunk,
}

/// A snapshot of the current stream state, returned by subscribe_and_get.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamSnapshot {
    pub chat_id: i64,
    pub reasoning_content: String,
    pub content: String,
    pub tool_calls: Vec<StreamToolCallDelta>,
    pub is_finished: bool,
    /// Sequence number of the last chunk reflected by this snapshot.
    pub seq: u64,
}

/// A stream subscriber: which connection it belongs to and its channel sender.
///
/// Dropping the sender closes the channel, which makes the connection's
/// forwarding task exit.
struct Subscriber {
    connection_id: String,
    sender: mpsc::UnboundedSender<StreamMessage>,
}

/// Internal state of an active stream.
struct StreamState {
    reasoning_content: String,
    content: String,
    tool_calls: Vec<StreamToolCallDelta>,
    subscribers: Vec<Subscriber>,
    is_finished: bool,
    seq: u64,
}

impl StreamState {
    fn new() -> Self {
        Self {
            reasoning_content: String::new(),
            content: String::new(),
            tool_calls: Vec::new(),
            subscribers: Vec::new(),
            is_finished: false,
            seq: 0,
        }
    }
}

/// Manages active streams for chats.
///
/// Streams are keyed by chat ID (1:1 relationship — only one active stream per chat).
/// The manager supports pushing content deltas, subscribing to stream updates,
/// unsubscribing, and finishing streams.
///
/// Subscription bookkeeping is per connection: each connection may hold at most
/// one subscription per chat. A repeated subscribe from the same connection
/// replaces the previous subscription (the old sender is dropped, closing the
/// old forwarding channel).
pub struct StreamManager {
    streams: RwLock<HashMap<i64, StreamState>>,
}

/// Shared reference to the StreamManager.
pub type SharedStreamManager = Arc<StreamManager>;

impl StreamManager {
    /// Create a new StreamManager.
    pub fn new() -> Self {
        Self {
            streams: RwLock::new(HashMap::new()),
        }
    }

    /// Push deltas to a stream. Creates the stream if it doesn't exist.
    /// Notifies all subscribers with the new chunk, stamped with the next
    /// sequence number.
    pub async fn push(
        &self,
        chat_id: i64,
        reasoning_delta: Option<String>,
        content_delta: Option<String>,
        tool_calls_delta: Option<Vec<StreamToolCallDelta>>,
    ) {
        let mut streams = self.streams.write().await;
        let state = streams.entry(chat_id).or_insert_with(StreamState::new);

        if state.is_finished {
            return; // Ignore pushes to finished streams
        }

        // Accumulate content
        if let Some(delta) = &reasoning_delta {
            state.reasoning_content.push_str(delta);
        }
        if let Some(delta) = &content_delta {
            state.content.push_str(delta);
        }
        if let Some(delta) = &tool_calls_delta {
            // Merge tool calls by index, or add new ones
            for new_call in delta {
                if let Some(existing) = state.tool_calls.iter_mut().find(|c| c.index == new_call.index) {
                    existing.arguments.push_str(&new_call.arguments);
                    // Update id and name if they were empty (first chunk had them)
                    if existing.id.is_empty() && !new_call.id.is_empty() {
                        existing.id = new_call.id.clone();
                    }
                    if existing.name.is_empty() && !new_call.name.is_empty() {
                        existing.name = new_call.name.clone();
                    }
                } else {
                    state.tool_calls.push(new_call.clone());
                }
            }
        }

        // Build chunk to send to subscribers
        let chunk = if let Some(delta) = reasoning_delta {
            Some(StreamChunk::ReasoningDelta { content: delta })
        } else if let Some(delta) = content_delta {
            Some(StreamChunk::ContentDelta { content: delta })
        } else if let Some(delta) = tool_calls_delta {
            Some(StreamChunk::ToolCallDelta { tool_calls: delta })
        } else {
            None
        };

        // Notify subscribers with the next sequence number
        if let Some(chunk) = chunk {
            state.seq += 1;
            let message = StreamMessage {
                seq: state.seq,
                chunk,
            };
            state
                .subscribers
                .retain(|subscriber| subscriber.sender.send(message.clone()).is_ok());
        }
    }

    /// Atomically get current stream state AND subscribe to future chunks.
    ///
    /// If the connection already has a subscription for this chat, it is
    /// replaced: the old sender is dropped (closing the old forwarding
    /// channel) before the new one is registered.
    ///
    /// Returns the snapshot (including its sequence number) and a receiver
    /// for future messages. If no stream exists for this chat, returns an
    /// empty, not-finished snapshot with `seq: 0`.
    pub async fn subscribe_and_get(
        &self,
        chat_id: i64,
        connection_id: &str,
    ) -> (StreamSnapshot, mpsc::UnboundedReceiver<StreamMessage>) {
        let mut streams = self.streams.write().await;
        let (sender, receiver) = mpsc::unbounded_channel();

        let state = streams.entry(chat_id).or_insert_with(StreamState::new);

        let snapshot = StreamSnapshot {
            chat_id,
            reasoning_content: state.reasoning_content.clone(),
            content: state.content.clone(),
            tool_calls: state.tool_calls.clone(),
            is_finished: state.is_finished,
            seq: state.seq,
        };

        // Replace any existing subscription held by this connection
        state
            .subscribers
            .retain(|subscriber| subscriber.connection_id != connection_id);

        // Only subscribe if stream is not finished
        if !state.is_finished {
            state.subscribers.push(Subscriber {
                connection_id: connection_id.to_string(),
                sender,
            });
        } else {
            // Stream already finished, send Finished (with final seq) immediately
            let _ = sender.send(StreamMessage {
                seq: state.seq,
                chunk: StreamChunk::Finished,
            });
            // Drop sender so receiver gets the Finished message then closes
        }

        (snapshot, receiver)
    }

    /// Remove a connection's subscription from a chat stream.
    ///
    /// Dropping the subscriber's sender closes its forwarding channel.
    /// Idempotent: unsubscribing without an active subscription is a no-op.
    pub async fn unsubscribe(&self, chat_id: i64, connection_id: &str) {
        let mut streams = self.streams.write().await;
        if let Some(state) = streams.get_mut(&chat_id) {
            state
                .subscribers
                .retain(|subscriber| subscriber.connection_id != connection_id);
        }
    }

    /// Remove a connection's subscriptions from all streams.
    ///
    /// Called when the connection is unregistered so its forwarding channels
    /// close immediately instead of lingering until each stream finishes.
    pub async fn remove_connection(&self, connection_id: &str) {
        let mut streams = self.streams.write().await;
        for state in streams.values_mut() {
            state
                .subscribers
                .retain(|subscriber| subscriber.connection_id != connection_id);
        }
    }

    /// Finish a stream. Returns the final snapshot.
    /// Sends Finished (stamped with the final sequence number) to all
    /// subscribers and clears them. The stream entry is removed after finishing.
    pub async fn finish(&self, chat_id: i64) -> StreamSnapshot {
        let mut streams = self.streams.write().await;

        let state = match streams.remove(&chat_id) {
            Some(state) => state,
            None => {
                // No stream exists — return empty finished snapshot
                return StreamSnapshot {
                    chat_id,
                    reasoning_content: String::new(),
                    content: String::new(),
                    tool_calls: Vec::new(),
                    is_finished: true,
                    seq: 0,
                };
            }
        };

        let snapshot = StreamSnapshot {
            chat_id,
            reasoning_content: state.reasoning_content.clone(),
            content: state.content.clone(),
            tool_calls: state.tool_calls.clone(),
            is_finished: true,
            seq: state.seq,
        };

        // Notify all subscribers that stream is finished
        for subscriber in &state.subscribers {
            let _ = subscriber.sender.send(StreamMessage {
                seq: state.seq,
                chunk: StreamChunk::Finished,
            });
        }
        // Dropping state drops all senders, closing the channels

        snapshot
    }

    /// Check if a stream exists and is active (not finished) for a chat.
    pub async fn is_active(&self, chat_id: i64) -> bool {
        let streams = self.streams.read().await;
        streams.get(&chat_id).map_or(false, |s| !s.is_finished)
    }
}

impl Default for StreamManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;

