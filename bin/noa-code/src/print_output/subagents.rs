use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use noa_code_core::{Block, Message, Role, StopReason, TokenUsage};
use serde_json::{Value, json};

use super::content::{content_block, stop_reason, usage_json};
use super::{Format, Output, identify_event, write_line};
use crate::managed_sessions::random_session_id;

pub(super) struct SubagentDelivery {
    pub(super) pending_init: Option<Vec<Value>>,
    pub(super) error: Option<io::Error>,
}

impl SubagentDelivery {
    pub(super) fn write(&mut self, event: Value) {
        if self.error.is_some() {
            return;
        }
        if let Some(pending) = &mut self.pending_init {
            pending.push(event);
        } else {
            self.error = write_line(&mut io::stdout().lock(), &event).err();
        }
    }
}

#[derive(Clone)]
pub(crate) struct SubagentOutput {
    session_id: String,
    forward_text: bool,
    delivery: Arc<Mutex<SubagentDelivery>>,
    forked_command: Option<Arc<Mutex<Option<Vec<Value>>>>>,
}

impl SubagentOutput {
    pub(crate) fn start(
        self,
        parent: Option<String>,
        skill: Option<&str>,
        forward_initial_prompt: bool,
    ) -> Option<Box<SubagentTranscript>> {
        let mut output = self;
        let (parent, finish_command) = if let Some(parent) = parent {
            (parent, false)
        } else {
            let skill = skill?;
            let id = random_session_id().ok()?;
            output.forked_command = Some(Arc::new(Mutex::new(Some(Vec::new()))));
            (format!("forked-command-{skill}-{id}"), true)
        };
        Some(Box::new(SubagentTranscript {
            output,
            parent,
            finish_command,
            forward_initial_prompt,
            initial_prompt: None,
            agent_id: String::new(),
            model: String::new(),
            usage: TokenUsage::default(),
        }))
    }

    fn write(&self, event: Value) {
        if let Some(command) = &self.forked_command
            && let Some(events) = &mut *command.lock().expect("forked command output")
        {
            events.push(event);
            return;
        }
        self.delivery.lock().expect("subagent output").write(event);
    }
}

pub(crate) struct SubagentTranscript {
    pub(crate) output: SubagentOutput,
    parent: String,
    finish_command: bool,
    forward_initial_prompt: bool,
    initial_prompt: Option<String>,
    pub(crate) agent_id: String,
    pub(crate) model: String,
    pub(crate) usage: TokenUsage,
}

impl SubagentTranscript {
    pub(crate) fn parent_tool_use_id(&self) -> &str {
        &self.parent
    }

    pub(crate) fn set_initial_prompt(&mut self, prompt: Option<&str>) {
        if self.forward_initial_prompt || self.output.forward_text {
            self.initial_prompt = prompt.map(str::to_owned);
        }
    }

    pub(crate) fn message(
        &mut self,
        message: &Message,
        stop: Option<&StopReason>,
        user_input: bool,
    ) {
        let content: Vec<_> = if user_input && let Some(prompt) = self.initial_prompt.take() {
            vec![json!({"type":"text","text":prompt})]
        } else {
            message
                .blocks
                .iter()
                .filter(|block| {
                    self.output.forward_text
                        || match block {
                            Block::ToolCall { .. }
                            | Block::ToolResult { .. }
                            | Block::AdvisorCall { .. } => true,
                            Block::Opaque { raw, .. } => raw["type"].as_str().is_some_and(|kind| {
                                matches!(kind, "tool_use" | "tool_result" | "server_tool_use")
                                    || kind.ends_with("_tool_result")
                            }),
                            _ => false,
                        }
                })
                .filter_map(content_block)
                .collect()
        };
        if content.is_empty() {
            return;
        }
        let mut event = match message.role {
            Role::Assistant => json!({
                "type":"assistant",
                "message":{
                    "type":"message", "role":"assistant", "model":self.model, "content":content,
                    "stop_reason":stop.and_then(stop_reason), "stop_sequence":null, "usage":usage_json(&self.usage),
                },
            }),
            Role::User => json!({"type":"user","message":{"role":"user","content":content}}),
        };
        event["parent_tool_use_id"] = json!(self.parent);
        event["agent_id"] = json!(self.agent_id);
        if identify_event(&self.output.session_id, &mut event).is_ok() {
            self.output.write(event);
        }
    }
}

impl Drop for SubagentTranscript {
    fn drop(&mut self) {
        if self.finish_command
            && let Some(command) = &self.output.forked_command
        {
            let mut command = command.lock().expect("forked command output");
            if let Some(events) = command.take() {
                let mut delivery = self.output.delivery.lock().expect("subagent output");
                for event in events {
                    delivery.write(event);
                }
            }
        }
    }
}

impl Output {
    pub(crate) fn enable_subagent_output(&mut self) {
        if self.format == Format::StreamJson {
            self.subagent_delivery = Some(Arc::new(Mutex::new(SubagentDelivery {
                pending_init: Some(Vec::new()),
                error: None,
            })));
        }
    }
}

impl<W: Write> Output<W> {
    pub(crate) fn subagent_output(&self, forward_text: bool) -> Option<SubagentOutput> {
        Some(SubagentOutput {
            session_id: self.session_id.clone(),
            forward_text,
            delivery: self.subagent_delivery.clone()?,
            forked_command: None,
        })
    }
}
