use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use noa_code_core::{
    Block, Message, ModelClient, ModelError, Provider, Request, Response, StopReason, Tool,
    ToolContext, ToolOutput, ToolSpec,
};
use serde_json::Value;
use serde_json::json;

use crate::*;

pub(super) struct Scripted {
    pub(super) responses: Mutex<Vec<Response>>,
    pub(super) seen: Arc<Mutex<Vec<Vec<Message>>>>,
}

#[async_trait]
impl ModelClient for Scripted {
    async fn send(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        self.seen.lock().unwrap().push(request.messages.to_vec());
        let response = self.responses.lock().unwrap().remove(0);
        for block in &response.blocks {
            if let Block::Text(text) = block {
                on_text(text);
            }
        }
        Ok(response)
    }
}

pub(super) struct Echo;

#[async_trait]
impl Tool for Echo {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "echo".into(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
        }
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        ToolOutput::ok(input["say"].as_str().unwrap_or("").to_string())
    }
}

#[derive(Default)]
pub(super) struct Log(pub(super) Vec<String>);

impl Observer for Log {
    fn on_text(&mut self, text: &str) {
        self.0.push(format!("text:{text}"));
    }
    fn on_tool_call(&mut self, name: &str, _: &Value) {
        self.0.push(format!("call:{name}"));
    }
    fn on_tool_result(&mut self, name: &str, output: &ToolOutput) {
        self.0.push(format!(
            "result:{name}:{}:{}",
            output.content, output.is_error
        ));
    }

    fn on_model_fallback(&mut self, from: &str, to: &str) {
        self.0.push(format!("fallback:{from}:{to}"));
    }

    fn on_model_access_fallback(&mut self, from: &str, to: &str) {
        self.0.push(format!("access:{from}:{to}"));
    }

    fn switch_on_refusal(&mut self, from: &str, to: &str) -> bool {
        self.0.push(format!("refusal:{from}:{to}"));
        true
    }

    fn on_primary_model(&mut self, model: &str) {
        self.0.push(format!("primary:{model}"));
    }

    fn on_auto_compaction(&mut self, pre_tokens: Option<u64>) {
        self.0.push(format!("compact:{pre_tokens:?}"));
    }

    fn after_auto_compaction<'a>(
        &'a mut self,
        summary: &'a str,
        _: Option<&'a Interrupt>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.0.push(format!("compact-summary:{summary}")) })
    }
}

pub(super) fn call(id: &str, name: &str, input: Value) -> Block {
    Block::ToolCall {
        id: id.into(),
        name: name.into(),
        input,
    }
}

pub(super) fn agent(responses: Vec<Response>) -> Agent {
    Agent {
        client: Box::new(Scripted {
            responses: Mutex::new(responses),
            seen: Arc::default(),
        }),
        fallback: None,
        tools: vec![Box::new(Echo)],
        system: "s".into(),
        system_update: Arc::default(),
        file_instructions: None,
        cx: ToolContext { cwd: "/w".into() },
        additional_directories: Vec::new(),
        max_turns: 5,
        retry: Retry::new(|_| Box::pin(async {})),
    }
}

pub(super) fn report_blocks() -> Vec<Block> {
    vec![
        Block::Text("First finding.\n".into()),
        Block::Opaque {
            provider: Provider::Anthropic,
            raw: json!({"type":"thinking","signature":"unchanged"}),
        },
        Block::Text("第二の指摘。".into()),
    ]
}

pub(super) struct Flaky {
    pub(super) results: Mutex<Vec<Result<Response, ModelError>>>,
    pub(super) seen: Arc<Mutex<Vec<Vec<Message>>>>,
}

#[async_trait]
impl ModelClient for Flaky {
    async fn send(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        self.seen.lock().unwrap().push(request.messages.to_vec());
        on_text("partial ");
        self.results.lock().unwrap().remove(0)
    }
}

#[derive(Default)]
pub(super) struct Retries {
    pub(super) log: Log,
    pub(super) retries: Vec<(u32, Duration, u32)>,
    pub(super) interrupt: Option<Interrupt>,
}

impl Observer for Retries {
    fn on_text(&mut self, text: &str) {
        self.log.on_text(text);
    }
    fn on_tool_call(&mut self, name: &str, input: &Value) {
        self.log.on_tool_call(name, input);
    }
    fn on_tool_result(&mut self, name: &str, output: &ToolOutput) {
        self.log.on_tool_result(name, output);
    }
    fn on_retry(&mut self, _: &ModelError, delay: Duration, attempt: u32, attempts: u32) {
        self.retries.push((attempt, delay, attempts));
        if let Some(interrupt) = &self.interrupt {
            interrupt.request();
        }
    }
    fn interrupt(&self) -> Option<Interrupt> {
        self.interrupt.clone()
    }
}

pub(super) fn flaky(
    results: Vec<Result<Response, ModelError>>,
) -> (Agent, Arc<Mutex<Vec<Vec<Message>>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut agent = agent(Vec::new());
    agent.client = Box::new(Flaky {
        results: Mutex::new(results),
        seen: seen.clone(),
    });
    (agent, seen)
}

pub(super) fn overloaded() -> Result<Response, ModelError> {
    Err(ModelError::Unavailable("overloaded_error: busy".into()))
}

pub(super) fn reply(blocks: Vec<Block>, stop: StopReason) -> Result<Response, ModelError> {
    Ok(Response {
        blocks,
        stop,
        cached_input_tokens: None,
    })
}

pub(super) struct HeldTool(pub(super) Interrupt);

#[async_trait]
impl Tool for HeldTool {
    fn spec(&self) -> ToolSpec {
        Echo.spec()
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        if input["wait"] == true {
            self.0.until(std::future::pending::<()>()).await;
            ToolOutput::ok("slow result")
        } else {
            ToolOutput::error("fast failure")
        }
    }
}

pub(super) struct CountingTool(pub(super) Arc<Mutex<Vec<String>>>);

#[async_trait]
impl Tool for CountingTool {
    fn spec(&self) -> ToolSpec {
        Echo.spec()
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        let output = Echo.run(input, cx).await;
        self.0.lock().unwrap().push(output.content.clone());
        output
    }
}
