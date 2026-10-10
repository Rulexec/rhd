//! `streamUnsubscribe` method types.
//!
//! Unsubscribe a connection from a chat stream, stopping delivery of future
//! `streamChunk` / `streamFinished` events to that connection.

use serde::{Deserialize, Serialize};

/// Parameters for the `streamUnsubscribe` method.
///
/// # Example JSON
/// ```json
/// {
///   "chatId": 123
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StreamUnsubscribeParams {
    /// ID of the chat whose stream to unsubscribe from.
    pub chat_id: i64,
}

/// Result of the `streamUnsubscribe` method.
///
/// # Example JSON
/// ```json
/// {
///   "success": true
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StreamUnsubscribeResult {
    /// Whether the unsubscribe succeeded.
    pub success: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_stream_unsubscribe_params_serialization() {
        let params = StreamUnsubscribeParams { chat_id: 123 };
        let json = serde_json::to_string(&params).unwrap();
        assert!(json.contains("\"chatId\":123"));

        let deserialized: StreamUnsubscribeParams = serde_json::from_str(&json).unwrap();
        assert_eq!(params, deserialized);
    }

    #[test]
    fn test_stream_unsubscribe_result_serialization() {
        let result = StreamUnsubscribeResult { success: true };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"success\":true"));

        let deserialized: StreamUnsubscribeResult = serde_json::from_str(&json).unwrap();
        assert_eq!(result, deserialized);
    }
}
