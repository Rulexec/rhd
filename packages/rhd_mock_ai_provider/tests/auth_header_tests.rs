use axum::{http::HeaderMap, routing::post, Json, Router};
use rhd_ai_client::{
    AiClient, ChatCompletionRequest, ChatCompletionResponse, ChatMessage, Choice, ResponseMessage,
};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

/// Start a minimal server that records the `Authorization` header of each
/// chat completion request and replies with a canned completion.
async fn start_auth_recording_server() -> (String, Arc<Mutex<Vec<Option<String>>>>) {
    let recorded: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_for_handler = Arc::clone(&recorded);

    let app = Router::new().route(
        "/v1/chat/completions",
        post(
            move |headers: HeaderMap, Json(_request): Json<ChatCompletionRequest>| {
                let recorded = Arc::clone(&recorded_for_handler);
                async move {
                    let authorization = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_string);
                    recorded.lock().unwrap().push(authorization);

                    Json(ChatCompletionResponse {
                        id: "chatcmpl-test".to_string(),
                        choices: vec![Choice {
                            message: ResponseMessage {
                                role: "assistant".to_string(),
                                content: Some("ok".to_string()),
                                tool_calls: None,
                            },
                            finish_reason: Some("stop".to_string()),
                        }],
                        usage: None,
                    })
                }
            },
        ),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });

    (format!("http://127.0.0.1:{}/v1", port), recorded)
}

fn sample_request() -> ChatCompletionRequest {
    ChatCompletionRequest {
        model: "test-model".to_string(),
        messages: vec![ChatMessage::User {
            content: "Hi".to_string(),
        }],
        tools: None,
        stream: false,
    }
}

/// A client created without an API key must not send an `Authorization`
/// header — providers without authentication reject or mishandle stray ones.
#[tokio::test]
async fn test_no_authorization_header_without_api_key() {
    let (base_url, recorded) = start_auth_recording_server().await;
    let client = AiClient::new(base_url, None);

    let response = client.chat_completion(sample_request()).await.unwrap();

    assert_eq!(response.choices.len(), 1);
    assert_eq!(*recorded.lock().unwrap(), vec![None]);
}

/// A client created with an API key must send it as a bearer token.
#[tokio::test]
async fn test_bearer_authorization_header_with_api_key() {
    let (base_url, recorded) = start_auth_recording_server().await;
    let client = AiClient::new(base_url, Some("test-key".to_string()));

    client.chat_completion(sample_request()).await.unwrap();

    assert_eq!(
        *recorded.lock().unwrap(),
        vec![Some("Bearer test-key".to_string())]
    );
}

/// The streaming endpoint must behave the same as the non-streaming one.
#[tokio::test]
async fn test_streaming_request_omits_authorization_header_without_api_key() {
    use futures_util::StreamExt;

    let (base_url, recorded) = start_auth_recording_server().await;
    let client = AiClient::new(base_url, None);

    let stream = client.chat_completion_stream(sample_request()).await.unwrap();
    let mut stream = Box::pin(stream);
    let _ = stream.next().await;

    assert_eq!(*recorded.lock().unwrap(), vec![None]);
}
