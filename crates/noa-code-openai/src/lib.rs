use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use noa_code_core::sse::SseDecoder;
use noa_code_core::{
    Block, Image, Message, ModelClient, ModelError, Pdf, PromptCache, Provider, Request, Response,
    Role, StopReason, TokenUsage, ToolResultPart, TurnEffort, decode_tool_arguments,
};
use serde_json::{Value, json};

mod prompt_cache;
mod stream;

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com";

#[derive(Clone)]
pub struct OpenAiClient {
    http: Arc<reqwest::Result<reqwest::Client>>,
    api_key: String,
    base_url: String,
    model: String,
    prompt_cache: PromptCache,
    pub effort: String,
    turn_effort: Option<TurnEffort>,
    pub compaction: bool,
}

impl OpenAiClient {
    pub fn new(api_key: String, base_url: String, model: String) -> Self {
        Self {
            http: Arc::new(http_client(Duration::from_secs(300))),
            api_key,
            base_url,
            model,
            prompt_cache: PromptCache::default(),
            effort: "high".into(),
            turn_effort: None,
            compaction: false,
        }
    }

    pub fn with_idle_timeout(mut self, timeout: Duration) -> Self {
        self.http = Arc::new(http_client(timeout));
        self
    }

    pub fn with_prompt_cache(mut self, prompt_cache: PromptCache) -> Self {
        self.prompt_cache = prompt_cache;
        self
    }

    pub fn with_turn_effort(mut self, effort: Option<TurnEffort>) -> Self {
        self.turn_effort = effort;
        self
    }

    fn effort_override(&self) -> Option<String> {
        self.turn_effort
            .as_ref()
            .and_then(|effort| effort(&self.model, &self.effort))
    }

    fn body(&self, request: &Request<'_>) -> Result<Value, ModelError> {
        let mut input = Vec::new();
        let supports_breakpoints = supports_prompt_cache_breakpoints(&self.model);
        if supports_breakpoints
            && let Some(system) = prompt_cache::system_message(request.system, self.prompt_cache)
        {
            input.push(system);
        }
        for message in request.messages {
            if let Some(attachments) = attachment_message(message)? {
                input.push(attachments);
                continue;
            }
            for block in &message.blocks {
                input.push(match block {
                    Block::Text(text) | Block::ModelContext(text) => json!({
                        "role": match message.role {
                            Role::User => "user",
                            Role::Assistant => "assistant",
                        },
                        "content": text,
                    }),
                    Block::ToolCall { id, name, input } => json!({
                        "type": "function_call", "call_id": id, "name": name,
                        "arguments": input.to_string(),
                    }),
                    Block::ToolResult { call_id, content, parts, is_error } => {
                        let text = if *is_error { format!("Tool error: {content}") } else { content.clone() };
                        let mut parts = parts.iter().filter_map(|part| match part {
                            ToolResultPart::Image(image) => Some(image_json(image)),
                            ToolResultPart::Pdf(pdf) => Some(pdf_json(pdf)),
                            ToolResultPart::Text(text) => Some(json!({"type":"input_text","text":text})),
                            ToolResultPart::McpServerError | ToolResultPart::Warning(_) | ToolResultPart::InvokedSkill(_) => None,
                        }).peekable();
                        let output = if parts.peek().is_none() {
                            Value::String(text)
                        } else {
                            let mut blocks = Vec::new();
                            if !text.trim().is_empty() {
                                blocks.push(json!({"type": "input_text", "text": text}));
                            }
                            blocks.extend(parts);
                            Value::Array(blocks)
                        };
                        json!({"type": "function_call_output", "call_id": call_id, "output": output})
                    }
                    Block::Opaque { provider: Provider::OpenAi, raw } => raw.clone(),
                    Block::Opaque { .. } | Block::AdvisorCall { .. } => return Err(ModelError::Protocol("foreign provider block in OpenAI history".into())),
                    Block::AdvisorThinkingBinding(_) => continue,
                    Block::Image(_) | Block::Pdf(_) => unreachable!("attachments already encoded"),
                });
            }
        }
        let mut tools: Vec<_> = request.tools.iter().collect();
        tools.sort_by(|left, right| left.name.cmp(&right.name));
        let tools: Vec<Value> = tools
            .into_iter()
            .map(|tool| {
                json!({
                    "type": "function", "name": tool.name, "description": tool.description,
                    "parameters": tool.input_schema, "strict": false,
                })
            })
            .collect();
        let turn_effort = self.effort_override();
        let mut body = json!({
            "model": self.model,
            "input": input,
            "tools": tools,
            "reasoning": {"effort": turn_effort.as_deref().unwrap_or(&self.effort)},
            "store": false,
            "stream": true,
            "include": ["reasoning.encrypted_content"],
        });
        if supports_breakpoints {
            let mode = match self.prompt_cache {
                PromptCache::Conversation => "implicit",
                PromptCache::StaticPrefix => "explicit",
            };
            body["prompt_cache_options"] = json!({"mode": mode});
        } else {
            body["instructions"] = prompt_cache::legacy_instructions(request.system);
        }
        if self.compaction {
            body["context_management"] = json!([{"type":"compaction","compact_threshold":100_000}]);
        }
        Ok(body)
    }
}

fn image_json(image: &Image) -> Value {
    json!({
        "type": "input_image",
        "image_url": format!("data:{};base64,{}", image.media_type(), image.base64()),
        "detail": "auto",
    })
}

fn pdf_json(pdf: &Pdf) -> Value {
    json!({
        "type":"input_file","filename":pdf.filename,
        "file_data":format!("data:application/pdf;base64,{}",pdf.base64()),
    })
}

fn attachment_message(message: &Message) -> Result<Option<Value>, ModelError> {
    if !message
        .blocks
        .iter()
        .any(|block| matches!(block, Block::Image(_) | Block::Pdf(_)))
    {
        return Ok(None);
    }
    if message.role != Role::User {
        return Err(ModelError::Protocol(
            "attachments require a user message".into(),
        ));
    }
    let content = message
        .blocks
        .iter()
        .filter(|block| !matches!(block, Block::Text(text) | Block::ModelContext(text) if text.trim().is_empty()))
        .map(|block| match block {
            Block::Text(text) | Block::ModelContext(text) => Ok(json!({"type": "input_text", "text": text})),
            Block::Image(image) => Ok(image_json(image)),
            Block::Pdf(pdf) => Ok(pdf_json(pdf)),
            _ => Err(ModelError::Protocol(
                "messages with attachments can only contain text, images and PDFs".into(),
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(json!({"role": "user", "content": content})))
}

fn supports_prompt_cache_breakpoints(model: &str) -> bool {
    let Some(version) = model.strip_prefix("gpt-") else {
        return false;
    };
    let mut components = version.split('-').next().unwrap_or_default().split('.');
    let major = components.next().and_then(|part| part.parse::<u32>().ok());
    let minor = components.next().and_then(|part| part.parse::<u32>().ok());
    major.is_some_and(|major| major > 5 || major == 5 && minor.is_some_and(|minor| minor >= 6))
}

fn http_client(idle_timeout: Duration) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .read_timeout(idle_timeout)
        .build()
}

fn request_error(error: reqwest::Error) -> ModelError {
    if error.is_timeout() {
        ModelError::Transport("timed out waiting for OpenAI response data".into())
    } else if error.is_builder() {
        ModelError::Protocol(format!("cannot build request: {}", error.without_url()))
    } else {
        ModelError::Transport(error.without_url().to_string())
    }
}

#[async_trait]
impl ModelClient for OpenAiClient {
    fn request_effort(&self) -> Option<String> {
        self.effort_override().or_else(|| Some(self.effort.clone()))
    }

    fn with_fork_effort(&self, base: &str, effort: TurnEffort) -> Option<Box<dyn ModelClient>> {
        let mut client = self.clone().with_turn_effort(Some(effort));
        client.effort = base.into();
        Some(Box::new(client))
    }

    async fn send(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        self.send_with_usage(request, on_text)
            .await
            .map(|(response, _)| response)
    }

    async fn send_with_usage(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        let mut response = self
            .http
            .as_ref()
            .as_ref()
            .map_err(|error| ModelError::Protocol(format!("cannot create OpenAI client: {error}")))?
            .post(format!(
                "{}/v1/responses",
                self.base_url.trim_end_matches('/')
            ))
            .bearer_auth(&self.api_key)
            .json(&self.body(request)?)
            .send()
            .await
            .map_err(request_error)?;
        let status = response.status();
        if !status.is_success() {
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok()?.parse().ok())
                .map(Duration::from_secs);
            let body = response.text().await.unwrap_or_else(|error| {
                format!(
                    "could not read HTTP error response: {}",
                    request_error(error)
                )
            });
            if let Some(detail) = context_overflow(status.as_u16(), &body) {
                return Err(ModelError::ContextOverflow(detail).redact(&self.api_key));
            }
            return Err(ModelError::Http {
                status: status.as_u16(),
                body,
                retry_after,
            }
            .redact(&self.api_key));
        }
        if response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
        {
            let mut decoder = SseDecoder::default();
            let mut stream = stream::Stream::default();
            while let Some(chunk) = response.chunk().await.map_err(request_error)? {
                for event in decoder.push(&chunk) {
                    if let Some(response) = stream
                        .event(&event?.data, on_text)
                        .map_err(|e| e.redact(&self.api_key))?
                    {
                        return Ok(response);
                    }
                }
            }
            return Err(ModelError::Transport(
                "OpenAI stream closed before a terminal response".into(),
            ));
        }
        let bytes = response.bytes().await.map_err(request_error)?;
        let body = serde_json::from_slice(&bytes)
            .map_err(|e| ModelError::Protocol(format!("invalid OpenAI response JSON: {e}")))?;
        decode(body, on_text).map_err(|e| e.redact(&self.api_key))
    }
}

const CONTEXT_LENGTH_EXCEEDED: &str = "context_length_exceeded";

fn context_overflow(status: u16, body: &str) -> Option<String> {
    let error = serde_json::from_str::<Value>(body).ok()?;
    let error = &error["error"];
    (status == 400 && error["code"] == CONTEXT_LENGTH_EXCEEDED).then(|| {
        format!(
            "HTTP {status}: {}",
            error["message"].as_str().unwrap_or(CONTEXT_LENGTH_EXCEEDED)
        )
    })
}

fn decode(
    body: Value,
    on_text: &mut dyn FnMut(&str),
) -> Result<(Response, TokenUsage), ModelError> {
    let mut stop = match body["status"].as_str() {
        Some("completed") => StopReason::EndTurn,
        Some("incomplete") if body["incomplete_details"]["reason"] == "max_output_tokens" => {
            StopReason::MaxTokens
        }
        Some("incomplete") if body["incomplete_details"]["reason"] == "content_filter" => {
            StopReason::Refusal(None)
        }
        Some("failed") => return Err(response_error(&body["error"])),
        status => {
            return Err(ModelError::Protocol(format!(
                "unexpected OpenAI response status: {status:?}"
            )));
        }
    };
    let mut blocks = Vec::new();
    let output = body["output"]
        .as_array()
        .ok_or_else(|| ModelError::Protocol("missing OpenAI output".into()))?;
    for item in output {
        match field(item, "type")? {
            "message" => {
                let content = item["content"]
                    .as_array()
                    .ok_or_else(|| ModelError::Protocol("missing OpenAI message content".into()))?;
                for part in content {
                    let text = match field(part, "type")? {
                        "output_text" => field(part, "text")?,
                        "refusal" => {
                            stop = StopReason::Refusal(None);
                            field(part, "refusal")?
                        }
                        kind => {
                            return Err(ModelError::Protocol(format!(
                                "unsupported OpenAI content: {kind}"
                            )));
                        }
                    };
                    on_text(text);
                    blocks.push(Block::Text(text.into()));
                }
            }
            "function_call" if matches!(stop, StopReason::EndTurn | StopReason::ToolUse) => {
                let arguments = field(item, "arguments")?;
                let input = decode_tool_arguments(arguments);
                stop = StopReason::ToolUse;
                blocks.push(Block::ToolCall {
                    id: field(item, "call_id")?.into(),
                    name: field(item, "name")?.into(),
                    input,
                });
            }
            "function_call" => {}
            "reasoning" | "compaction" => blocks.push(Block::Opaque {
                provider: Provider::OpenAi,
                raw: item.clone(),
            }),
            kind => {
                return Err(ModelError::Protocol(format!(
                    "unsupported OpenAI item: {kind}"
                )));
            }
        }
    }
    let usage = &body["usage"];
    let details = &usage["input_tokens_details"];
    let usage = TokenUsage {
        input_tokens: usage["input_tokens"].as_u64(),
        cache_read_input_tokens: details["cached_tokens"].as_u64(),
        cache_write_input_tokens: details["cache_write_tokens"].as_u64(),
        output_tokens: usage["output_tokens"].as_u64(),
        ..TokenUsage::default()
    };
    let response = Response {
        blocks,
        stop,
        cached_input_tokens: usage.cache_read_input_tokens,
    };
    Ok((response, usage))
}

fn response_error(error: &Value) -> ModelError {
    let code = error["code"].as_str().unwrap_or("");
    let message = format!(
        "OpenAI response failed: {code}: {}",
        error["message"].as_str().unwrap_or("")
    );
    match code {
        "server_error" | "rate_limit_exceeded" => ModelError::Unavailable(message),
        CONTEXT_LENGTH_EXCEEDED => ModelError::ContextOverflow(message),
        _ => ModelError::Protocol(message),
    }
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str, ModelError> {
    value[name]
        .as_str()
        .ok_or_else(|| ModelError::Protocol(format!("missing OpenAI field: {name}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_code_core::Image;

    fn decode(body: Value, on_text: &mut dyn FnMut(&str)) -> Result<Response, ModelError> {
        super::decode(body, on_text).map(|(response, _)| response)
    }

    #[test]
    fn sends_text_and_images_together_in_one_user_message() {
        let client = OpenAiClient::new("k".into(), DEFAULT_BASE_URL.into(), "gpt-5.5".into());
        let messages = [Message {
            role: Role::User,
            blocks: vec![
                Block::Text("before".into()),
                Block::Image(Image::from_base64("image/png", "iVBORw0KGgo=").unwrap()),
                Block::Text(String::new()),
                Block::Text("after".into()),
            ],
        }];
        let body = client
            .body(&Request {
                system: "",
                tools: &[],
                messages: &messages,
            })
            .unwrap();
        assert_eq!(
            body["input"],
            json!([{"role":"user","content":[
                {"type":"input_text","text":"before"},
                {"type":"input_image","image_url":"data:image/png;base64,iVBORw0KGgo=","detail":"auto"},
                {"type":"input_text","text":"after"},
            ]}])
        );
    }

    #[test]
    fn sends_image_content_inside_the_matching_function_output() {
        let client = OpenAiClient::new("k".into(), DEFAULT_BASE_URL.into(), "gpt-5.5".into());
        let messages = [Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "image-call".into(),
                content: String::new(),
                parts: vec![ToolResultPart::Image(
                    Image::from_base64("image/png", "iVBORw0KGgo=").unwrap(),
                )],
                is_error: false,
            }],
        }];
        let body = client
            .body(&Request {
                system: "",
                tools: &[],
                messages: &messages,
            })
            .unwrap();
        assert_eq!(
            body["input"],
            json!([{"type":"function_call_output","call_id":"image-call","output":[
                {"type":"input_image","image_url":"data:image/png;base64,iVBORw0KGgo=","detail":"auto"},
            ]}])
        );
    }

    #[test]
    fn mcp_error_origin_does_not_change_serialized_tool_output() {
        let client = OpenAiClient::new("k".into(), DEFAULT_BASE_URL.into(), "gpt-5.5".into());
        let messages = [Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "mcp-call".into(),
                content: "Invalid fixture input".into(),
                parts: vec![ToolResultPart::McpServerError],
                is_error: true,
            }],
        }];
        let body = client
            .body(&Request {
                system: "",
                tools: &[],
                messages: &messages,
            })
            .unwrap();
        assert_eq!(
            body["input"],
            json!([{"type":"function_call_output","call_id":"mcp-call","output":"Tool error: Invalid fixture input"}])
        );
    }

    #[test]
    fn sends_pdf_files_inside_the_matching_function_output() {
        let client = OpenAiClient::new("k".into(), DEFAULT_BASE_URL.into(), "gpt-5.5".into());
        let pdf = noa_code_core::Pdf::from_base64("fixture.pdf".into(), "JVBERi0xLjQK").unwrap();
        let messages = [Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "pdf-call".into(),
                content: String::new(),
                parts: vec![ToolResultPart::Pdf(pdf)],
                is_error: false,
            }],
        }];
        let body = client
            .body(&Request {
                system: "",
                tools: &[],
                messages: &messages,
            })
            .unwrap();
        assert_eq!(
            body["input"],
            json!([
                {"type":"function_call_output","call_id":"pdf-call","output":[
                    {"type":"input_file","filename":"fixture.pdf","file_data":"data:application/pdf;base64,JVBERi0xLjQK"},
                ]}
            ])
        );
    }

    #[test]
    fn sends_a_pdf_with_the_text_of_the_same_user_message() {
        let client = OpenAiClient::new("k".into(), DEFAULT_BASE_URL.into(), "gpt-5.5".into());
        let pdf = Pdf::from_base64("fixture.pdf".into(), "JVBERi0xLjQK").unwrap();
        let messages = [Message {
            role: Role::User,
            blocks: vec![
                Block::Text("Summarize @fixture.pdf".into()),
                Block::Pdf(pdf),
            ],
        }];
        let body = client
            .body(&Request {
                system: "",
                tools: &[],
                messages: &messages,
            })
            .unwrap();
        assert_eq!(
            body["input"],
            json!([
                {"role":"user","content":[
                    {"type":"input_text","text":"Summarize @fixture.pdf"},
                    {"type":"input_file","filename":"fixture.pdf","file_data":"data:application/pdf;base64,JVBERi0xLjQK"},
                ]}
            ])
        );
    }

    #[test]
    fn reusable_instructions_precede_openai_conversation_history() {
        let client = OpenAiClient::new("k".into(), DEFAULT_BASE_URL.into(), "gpt-6.2-sol".into());
        let messages = [Message {
            role: Role::User,
            blocks: vec![Block::Text("Changing task".into())],
        }];
        let body = client
            .body(&Request {
                system: "Repository instructions",
                tools: &[],
                messages: &messages,
            })
            .unwrap();
        assert_eq!(
            body["input"],
            json!([
                {"role":"developer","content":[{"type":"input_text","text":"Repository instructions",
                    "prompt_cache_breakpoint":{"mode":"explicit"}}]},
                {"role":"user","content":"Changing task"},
            ])
        );
        assert!(body.get("instructions").is_none());
        assert_eq!(body["prompt_cache_options"]["mode"], "implicit");
    }

    #[test]
    fn single_turn_review_only_marks_its_fixed_instructions() {
        let client = OpenAiClient::new("k".into(), DEFAULT_BASE_URL.into(), "gpt-6.2-sol".into())
            .with_prompt_cache(PromptCache::StaticPrefix);
        let messages = [Message {
            role: Role::User,
            blocks: vec![Block::Text("Changing diff and verification".into())],
        }];
        let body = client
            .body(&Request {
                system: "Fixed review rubric",
                tools: &[],
                messages: &messages,
            })
            .unwrap();
        assert_eq!(body["prompt_cache_options"], json!({"mode":"explicit"}));
        assert_eq!(
            body["input"][0]["content"][0]["prompt_cache_breakpoint"],
            json!({"mode":"explicit"})
        );
        assert_eq!(
            body["input"][0]["content"][0]["text"],
            "Fixed review rubric"
        );
        assert_eq!(
            body["input"][1],
            json!({"role":"user","content":"Changing diff and verification"})
        );
    }

    #[test]
    fn tool_registration_order_does_not_change_the_request_prefix() {
        let client = OpenAiClient::new("k".into(), DEFAULT_BASE_URL.into(), "gpt-6.2-sol".into());
        let tools: Vec<_> = ["read", "glob", "bash"]
            .map(|name| noa_code_core::ToolSpec {
                name: name.into(),
                description: format!("Use {name}"),
                input_schema: json!({"type":"object","properties":{}}),
            })
            .into();
        let mut reversed = tools.clone();
        reversed.reverse();
        let body = |tools: &[_]| {
            client
                .body(&Request {
                    system: "Fixed instructions",
                    tools,
                    messages: &[],
                })
                .unwrap()
        };
        let first = body(&tools);
        assert_eq!(first, body(&reversed));
        assert_eq!(first["tools"][0]["name"], "bash");
        assert_eq!(first["tools"][1]["name"], "glob");
        assert_eq!(first["tools"][2]["name"], "read");
        assert_eq!(tools[0].name, "read");
        reversed[0].description = "Changed tool behavior".into();
        assert_ne!(first, body(&reversed));
    }

    #[test]
    fn dynamic_instructions_leave_replayed_history_unchanged() {
        use noa_code_core::instruction_markdown::SYSTEM_PROMPT_DYNAMIC_BOUNDARY;

        let client = OpenAiClient::new("k".into(), DEFAULT_BASE_URL.into(), "gpt-6.2-sol".into())
            .with_prompt_cache(PromptCache::StaticPrefix);
        let reasoning =
            json!({"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"opaque"});
        let messages = [
            Message {
                role: Role::User,
                blocks: vec![Block::Text("Original task".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Opaque {
                    provider: Provider::OpenAi,
                    raw: reasoning.clone(),
                }],
            },
        ];
        let body = client
            .body(&Request {
                system: &format!("Fixed\n{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}\nChanging"),
                tools: &[],
                messages: &messages,
            })
            .unwrap();
        assert_eq!(body["prompt_cache_options"]["mode"], "explicit");
        assert_eq!(body["input"][0]["content"][0]["text"], "Fixed");
        assert_eq!(
            body["input"][0]["content"][1],
            json!({"type":"input_text","text":"Changing"})
        );
        assert_eq!(
            body["input"][1],
            json!({"role":"user","content":"Original task"})
        );
        assert_eq!(body["input"][2], reasoning);
    }

    #[test]
    fn earlier_models_keep_their_compatible_instruction_format() {
        for model in ["gpt-5.5", "gpt-4.1", "configured"] {
            let client = OpenAiClient::new("k".into(), DEFAULT_BASE_URL.into(), model.into())
                .with_prompt_cache(PromptCache::StaticPrefix);
            let body = client
                .body(&Request {
                    system: "\nOriginal instructions\n",
                    tools: &[],
                    messages: &[],
                })
                .unwrap();
            assert_eq!(body["instructions"], "\nOriginal instructions\n");
            assert_eq!(body["input"], json!([]));
            assert!(body.get("prompt_cache_options").is_none());

            let body = client
                .body(&Request {
                    system: "Fixed\n__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__\nChanging context",
                    tools: &[],
                    messages: &[],
                })
                .unwrap();
            assert_eq!(body["instructions"], "Fixed\n\nChanging context");
            assert_eq!(body["input"], json!([]));
            assert!(body.get("prompt_cache_options").is_none());
        }
    }

    #[test]
    fn malformed_function_arguments_reach_the_tool_as_invalid_input() {
        let call = |id: &str, arguments: &str| json!({"type":"function_call", "call_id":id, "name":"read", "arguments":arguments});
        let result = decode(
            json!({"status":"completed", "output":[
                {"type":"message","content":[{"type":"output_text","text":"Reading."}]},
                call("bad", "{\"path\":"),
                call("list", "[1]"),
                call("empty", ""),
                call("good", "{\"path\":\"a\"}"),
            ]}),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(result.stop, StopReason::ToolUse);
        let inputs: Vec<_> = result
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::ToolCall { id, input, .. } => Some((id.as_str(), input.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            inputs,
            [
                ("bad", json!({"INVALID_JSON": "{\"path\":"})),
                ("list", json!({"INVALID_JSON": "[1]"})),
                ("empty", json!({})),
                ("good", json!({"path": "a"})),
            ]
        );
        assert_eq!(result.blocks[0], Block::Text("Reading.".into()));
    }

    #[test]
    fn stateless_requests_replay_reasoning_and_function_outputs() {
        let reasoning =
            json!({"type":"reasoning", "id":"rs_1", "summary":[], "encrypted_content":"opaque"});
        let result = decode(json!({"status":"completed", "output":[reasoning, {
            "type":"function_call", "call_id":"c1", "name":"read", "arguments":"{\"path\":\"a\"}"
        }]}), &mut |_| {}).unwrap();
        assert_eq!(result.stop, StopReason::ToolUse);
        let messages = [
            Message {
                role: Role::Assistant,
                blocks: result.blocks,
            },
            Message {
                role: Role::User,
                blocks: vec![Block::ToolResult {
                    call_id: "c1".into(),
                    content: "data".into(),
                    parts: Vec::new(),
                    is_error: false,
                }],
            },
            Message {
                role: Role::User,
                blocks: vec![Block::ModelContext("batch guidance".into())],
            },
        ];
        let client = OpenAiClient::new("k".into(), DEFAULT_BASE_URL.into(), "configured".into());
        let body = client
            .body(&Request {
                system: "s",
                tools: &[],
                messages: &messages,
            })
            .unwrap();
        assert_eq!(body["model"], "configured");
        assert_eq!(body["instructions"], "s");
        assert!(body.get("prompt_cache_options").is_none());
        assert_eq!(body["store"], false);
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(body["input"][0], reasoning);
        assert_eq!(body["input"][1]["type"], "function_call");
        assert_eq!(
            body["input"][2],
            json!({"type":"function_call_output","call_id":"c1","output":"data"})
        );
        assert_eq!(
            body["input"][3],
            json!({"role":"user","content":"batch guidance"})
        );
    }

    #[test]
    fn incomplete_and_refused_responses_do_not_request_tool_execution() {
        let result = decode(
            json!({"status":"incomplete","incomplete_details":{
            "reason":"max_output_tokens"
        },"output":[{"type":"function_call", "arguments":"{"}]}),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(result.stop, StopReason::MaxTokens);
        let result = decode(
            json!({"status":"completed","output":[{
                "type":"message","content":[{"type":"refusal","refusal":"denied"}]
            }]}),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(result.stop, StopReason::Refusal(None));
    }

    #[test]
    fn compaction_items_round_trip_and_report_cache_reads() {
        let compact = json!({"type":"compaction","id":"cmp_1","encrypted_content":"opaque"});
        let response = decode(
            json!({"status":"completed","output":[compact, {
            "type":"message","content":[{"type":"output_text","text":"done"}],
        }],"usage":{"input_tokens_details":{"cached_tokens": 1024}}}),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(response.cached_input_tokens, Some(1024));
        let messages = [Message {
            role: Role::Assistant,
            blocks: response.blocks,
        }];
        let mut client =
            OpenAiClient::new("k".into(), DEFAULT_BASE_URL.into(), "configured".into());
        client.compaction = true;
        let body = client
            .body(&Request {
                system: "s",
                tools: &[],
                messages: &messages,
            })
            .unwrap();
        assert_eq!(body["input"][0], compact);
        assert_eq!(body["context_management"][0]["type"], "compaction");
    }

    async fn reply_once(response: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 65_536];
            let _ = socket.read(&mut buf).await.unwrap();
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        base
    }

    #[tokio::test]
    async fn rate_limits_are_transient_with_retry_after_and_bad_requests_are_not() {
        let messages = [Message {
            role: Role::User,
            blocks: vec![Block::Text("hi".into())],
        }];
        let request = Request {
            system: "s",
            tools: &[],
            messages: &messages,
        };
        let base = reply_once(
            "HTTP/1.1 429 Too Many Requests\r\nretry-after: 7\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
        )
        .await;
        let client = OpenAiClient::new("k".into(), base, "m".into());
        let error = client.send(&request, &mut |_| {}).await.unwrap_err();
        assert!(matches!(error, ModelError::Http { status: 429, .. }));
        assert!(error.is_transient());
        assert_eq!(error.retry_after(), Some(Duration::from_secs(7)));

        let base = reply_once(
            "HTTP/1.1 400 Bad Request\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
        )
        .await;
        let client = OpenAiClient::new("k".into(), base, "m".into());
        let error = client.send(&request, &mut |_| {}).await.unwrap_err();
        assert!(!error.is_transient());

        let base = reply_once(
            "HTTP/1.1 200 OK\r\ncontent-length: 100\r\nconnection: close\r\n\r\n{\"status\":",
        )
        .await;
        let client = OpenAiClient::new("k".into(), base, "m".into());
        let error = client.send(&request, &mut |_| {}).await.unwrap_err();
        assert!(matches!(error, ModelError::Transport(_)), "{error}");
    }

    #[test]
    fn failed_responses_are_transient_only_for_server_errors() {
        let failed = |code: &str| {
            decode(
                json!({"status":"failed","error":{"code":code,"message":"m"}}),
                &mut |_| {},
            )
            .unwrap_err()
        };
        assert!(failed("server_error").is_transient());
        assert!(failed("rate_limit_exceeded").is_transient());
        assert!(!failed("invalid_prompt").is_transient());
        assert!(matches!(
            failed("context_length_exceeded"),
            ModelError::ContextOverflow(message) if message.contains("context_length_exceeded")
        ));
    }

    #[test]
    fn only_an_oversized_input_is_a_context_overflow() {
        let error = |code: &str| {
            json!({"error":{"message":"Your input exceeds the context window of this model.","type":"invalid_request_error","param":"input","code":code}}).to_string()
        };
        assert_eq!(
            context_overflow(400, &error("context_length_exceeded")).as_deref(),
            Some("HTTP 400: Your input exceeds the context window of this model.")
        );
        assert_eq!(context_overflow(400, &error("invalid_value")), None);
        assert_eq!(
            context_overflow(500, &error("context_length_exceeded")),
            None
        );
        assert_eq!(context_overflow(400, "not json"), None);
    }

    #[tokio::test]
    async fn a_request_that_cannot_be_built_is_not_retried() {
        let messages = [Message {
            role: Role::User,
            blocks: vec![Block::Text("hi".into())],
        }];
        let client = OpenAiClient::new("bad\nkey".into(), "http://127.0.0.1:9".into(), "m".into());
        let error = client
            .send(
                &Request {
                    system: "s",
                    tools: &[],
                    messages: &messages,
                },
                &mut |_| {},
            )
            .await
            .unwrap_err();
        assert!(matches!(error, ModelError::Protocol(_)), "{error}");
    }
}
