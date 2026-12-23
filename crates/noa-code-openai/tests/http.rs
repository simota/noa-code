use std::time::Duration;

use noa_code_core::{Block, Message, ModelClient, ModelError, Request, Response, Role, StopReason};
use noa_code_openai::OpenAiClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const IDLE: Duration = Duration::from_millis(400);
const SSE_HEADERS: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nConnection: close\r\n\r\n";
const COMPLETED: &str = r#"{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"hello"}]}]}"#;

async fn exchange(
    respond: impl AsyncFnOnce(&mut TcpStream),
) -> (Result<Response, ModelError>, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let client =
        OpenAiClient::new("test-key".into(), base, "test-model".into()).with_idle_timeout(IDLE);
    let messages = [Message {
        role: Role::User,
        blocks: vec![Block::Text("hi".into())],
    }];
    let request = Request {
        system: "test",
        tools: &[],
        messages: &messages,
    };
    let server = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut chunk = [0; 4096];
        assert!(socket.read(&mut chunk).await.unwrap() > 0);
        respond(&mut socket).await;
        socket
    };
    let mut seen = String::new();
    let mut on_text = |text: &str| seen.push_str(text);
    let (result, _connection) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(client.send(&request, &mut on_text), server)
    })
    .await
    .expect("client must finish while the server connection is still open");
    (result, seen)
}

#[tokio::test]
async fn an_active_stream_can_outlast_the_idle_limit() {
    let (response, shown) = exchange(async |socket| {
        socket.write_all(SSE_HEADERS).await.unwrap();
        for _ in 0..8 {
            socket.write_all(b": keep-alive\n\n").await.unwrap();
            tokio::time::sleep(IDLE / 5).await;
        }
        let event =
            format!("data: {{\"type\":\"response.completed\",\"response\":{COMPLETED}}}\n\n");
        socket.write_all(event.as_bytes()).await.unwrap();
    })
    .await;
    let response = response.unwrap();
    assert_eq!(response.stop, StopReason::EndTurn);
    assert_eq!(response.blocks, [Block::Text("hello".into())]);
    assert_eq!(shown, "hello");
}

#[tokio::test]
async fn waiting_for_response_headers_or_a_stalled_success_body_is_transient() {
    for prefix in [
        &b""[..],
        SSE_HEADERS,
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{",
    ] {
        let (response, shown) = exchange(async |socket| {
            socket.write_all(prefix).await.unwrap();
        })
        .await;
        let error = response.unwrap_err();
        assert!(matches!(error, ModelError::Transport(_)), "{error}");
        assert!(error.is_transient());
        assert!(error.to_string().contains("timed out"), "{error}");
        assert!(shown.is_empty());
    }
}

#[tokio::test]
async fn invalid_utf8_cannot_change_confirmed_tool_arguments() {
    let response = br#"data: {"type":"response.completed","response":{"status":"completed","output":[{"type":"function_call","call_id":"c","name":"write","arguments":"{\"path\":\"bad"#;
    for (bytes, valid) in [(&b"\xff"[..], false), ("�".as_bytes(), true)] {
        let (response, _) = exchange(async |socket| {
            socket.write_all(SSE_HEADERS).await.unwrap();
            socket.write_all(response).await.unwrap();
            socket.write_all(bytes).await.unwrap();
            socket.write_all(b"path\\\"}\"}]}}\n\n").await.unwrap();
        })
        .await;
        if valid {
            let response = response.unwrap();
            assert!(
                matches!(&response.blocks[..], [Block::ToolCall { input, .. }] if input["path"] == "bad�path")
            );
        } else {
            assert!(
                matches!(response, Err(ModelError::Protocol(message)) if message.contains("UTF-8"))
            );
        }
    }
}

#[tokio::test]
async fn streamed_errors_redact_the_key_and_preserve_the_cause() {
    let (response, _) = exchange(async |socket| {
        socket.write_all(SSE_HEADERS).await.unwrap();
        socket.write_all(b"data: {\"type\":\"error\",\"code\":\"server_error\",\"message\":\"test-key: busy\"}\n\n").await.unwrap();
    }).await;
    let error = response.unwrap_err();
    assert!(error.is_transient());
    assert!(error.to_string().contains("[redacted]: busy"));
    assert!(!error.to_string().contains("test-key"));
}

#[tokio::test]
async fn a_stalled_error_body_preserves_the_status_and_retry_delay() {
    let (response, _) = exchange(async |socket| {
        socket
            .write_all(
                b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 7\r\nContent-Length: 100\r\n\r\n{",
            )
            .await
            .unwrap();
    })
    .await;
    let error = response.unwrap_err();
    assert!(
        matches!(error, ModelError::Http { status: 429, .. }),
        "{error}"
    );
    assert_eq!(error.retry_after(), Some(Duration::from_secs(7)));
}

#[tokio::test]
async fn a_slow_json_endpoint_still_returns_the_complete_response() {
    let (response, shown) = exchange(async |socket| {
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            COMPLETED.len()
        );
        socket.write_all(headers.as_bytes()).await.unwrap();
        for chunk in COMPLETED.as_bytes().chunks(10) {
            socket.write_all(chunk).await.unwrap();
            tokio::time::sleep(IDLE / 5).await;
        }
    })
    .await;
    assert_eq!(response.unwrap().blocks, [Block::Text("hello".into())]);
    assert_eq!(shown, "hello");
}
