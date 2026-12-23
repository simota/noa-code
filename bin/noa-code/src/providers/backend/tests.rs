use std::time::Duration;

use noa_code_core::{Block, Message, Request, Role};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::settings::ModelCaching;

async fn read_request(socket: &mut TcpStream) -> Value {
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert!(line.starts_with("POST "));
    let mut length = None;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; length.unwrap()];
    reader.read_exact(&mut body).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn response(backend: Backend) -> String {
    let events = match backend {
        Backend::Anthropic => vec![
            json!({"type":"message_start","message":{}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"ok"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ],
        Backend::Openai => vec![json!({"type":"response.completed","response":{
            "status":"completed","output":[{"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"ok"}]}]
        }})],
    };
    let body: String = events
        .into_iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

async fn hook_requests(
    backend: Backend,
    prompt_cache: Option<PromptCache>,
    caching: ModelCaching,
    turns: usize,
) -> Vec<Value> {
    tokio::time::timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut api = Api::new(
            "fixture-key".into(),
            format!("http://{}", listener.local_addr().unwrap()),
        );
        api.model_caching = caching;
        let model = match backend {
            Backend::Anthropic => "claude-sonnet-4-6",
            Backend::Openai => "gpt-6.2-sol",
        };
        let client = match prompt_cache {
            Some(policy) => backend.hook_client_with_cache(api, model.into(), policy),
            None => backend.hook_client(api, model.into()),
        };
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..turns {
                let (mut socket, _) = listener.accept().await.unwrap();
                requests.push(read_request(&mut socket).await);
                socket
                    .write_all(response(backend).as_bytes())
                    .await
                    .unwrap();
            }
            requests
        });
        let mut messages = vec![Message {
            role: Role::User,
            blocks: vec![Block::Text("Check the evidence.".into())],
        }];
        for _ in 0..turns {
            let reply = client
                .send(
                    &Request {
                        system: "Apply the stable evaluation rules.",
                        tools: &[],
                        messages: &messages,
                    },
                    &mut |_| {},
                )
                .await
                .unwrap();
            assert_eq!(reply.stop, noa_code_core::StopReason::EndTurn);
            messages.push(Message {
                role: Role::Assistant,
                blocks: reply.blocks,
            });
            messages.push(Message {
                role: Role::User,
                blocks: vec![Block::Text("Check the new evidence.".into())],
            });
        }
        server.await.unwrap()
    })
    .await
    .expect("hook requests must finish")
}

#[tokio::test]
async fn single_request_helpers_cache_only_the_static_prefix() {
    for backend in [Backend::Anthropic, Backend::Openai] {
        let requests = hook_requests(backend, None, ModelCaching::default(), 1).await;
        let request = &requests[0];
        match backend {
            Backend::Anthropic => {
                assert!(request.get("cache_control").is_none());
                assert_eq!(
                    request["system"][0]["cache_control"],
                    json!({"type":"ephemeral"})
                );
                assert_eq!(request["max_tokens"], 16_000);
                assert_eq!(request["output_config"]["effort"], "low");
                assert_eq!(request["thinking"]["type"], "disabled");
            }
            Backend::Openai => {
                assert_eq!(request["prompt_cache_options"]["mode"], "explicit");
                assert_eq!(
                    request["input"][0]["content"][0]["prompt_cache_breakpoint"]["mode"],
                    "explicit"
                );
                assert_eq!(request["reasoning"]["effort"], "low");
            }
        }
    }
}

#[tokio::test]
async fn agent_hook_clients_cache_the_growing_conversation() {
    for backend in [Backend::Anthropic, Backend::Openai] {
        let requests = hook_requests(
            backend,
            Some(PromptCache::Conversation),
            ModelCaching::default(),
            2,
        )
        .await;
        for request in &requests {
            match backend {
                Backend::Anthropic => {
                    assert_eq!(request["cache_control"], json!({"type":"ephemeral"}));
                }
                Backend::Openai => {
                    assert_eq!(request["prompt_cache_options"]["mode"], "implicit");
                }
            }
        }
        let history = if backend == Backend::Anthropic {
            assert_eq!(requests[0]["system"], requests[1]["system"]);
            "messages"
        } else {
            "input"
        };
        let initial = requests[0][history].as_array().unwrap();
        let continued = requests[1][history].as_array().unwrap();
        assert_eq!(&continued[..initial.len()], initial);
        assert_eq!(continued.len(), initial.len() + 2);
    }
}

#[tokio::test]
async fn hook_cache_policies_preserve_global_and_model_disable_switches() {
    for frame in [json!([["sonnet", null]]), json!({"all":true,"models":[]})] {
        for policy in [None, Some(PromptCache::Conversation)] {
            let requests = hook_requests(
                Backend::Anthropic,
                policy,
                ModelCaching::decode(&frame, Default::default()),
                1,
            )
            .await;
            assert!(requests[0].get("cache_control").is_none());
            assert_eq!(requests[0]["system"], "Apply the stable evaluation rules.");
        }
    }
}
