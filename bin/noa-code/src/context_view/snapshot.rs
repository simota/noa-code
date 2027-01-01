use std::fmt::Write as _;
use std::sync::Arc;

use noa_code_agent::SessionContext;
use noa_code_anthropic::ThinkingConfig;
use noa_code_core::{Message, Request, Role, TokenUsage, ToolSpec};
use serde_json::{Value, json};

use super::capacity::{Capacity, Category, Counts, grid, percent};
use super::message_tokens::MessageTokens;
use super::{FullContext, TerminalReport, Window, total_input};
use crate::print_input::SessionResponse;
use crate::providers::{Api, Backend};
use crate::tui::safe_text;

#[derive(Clone, Default)]
pub(crate) struct Snapshot {
    pub(super) system: Arc<str>,
    pub(super) system_without_memory: Option<Arc<str>>,
    pub(super) tools: Arc<[ToolSpec]>,
    pub(super) history: Arc<Vec<Message>>,
    pub(super) prompt_tokens: u64,
    pub(super) builtin_tokens: u64,
    pub(super) mcp_tokens: u64,
    pub(super) memory_tokens: u64,
    pub(super) memory_files: Vec<Value>,
    pub(super) mcp_tools: Vec<Value>,
    pub(super) messages: MessageTokens,
    pub(super) api_usage: Option<TokenUsage>,
    pub(super) unmeasured: u64,
}

impl Snapshot {
    pub(crate) fn from_history(
        system: &str,
        tools: impl Iterator<Item = ToolSpec>,
        messages: &[Message],
        context: &SessionContext,
    ) -> Self {
        let messages = context
            .compaction
            .as_ref()
            .map_or(std::borrow::Cow::Borrowed(messages), |summary| {
                summary.project(messages, None)
            });
        Self {
            api_usage: context.usage.clone(),
            ..Self::measure(system, tools, Arc::new(messages.into_owned()))
        }
    }

    pub(crate) fn request(&mut self, request: &Request<'_>) {
        let history = if self.history.as_slice() == request.messages {
            self.history.clone()
        } else {
            Arc::new(request.messages.to_vec())
        };
        *self = Self {
            api_usage: self.api_usage.take(),
            unmeasured: self.unmeasured,
            ..Self::measure(request.system, request.tools.iter().cloned(), history)
        };
    }

    pub(crate) fn usage(&mut self, usage: TokenUsage) {
        self.api_usage = (usage != TokenUsage::default()).then_some(usage);
        self.unmeasured = 0;
    }

    pub(crate) fn append(&mut self, message: &Message) {
        let additional = self.messages.push(message);
        Arc::make_mut(&mut self.history).push(message.clone());
        if message.role == Role::User
            || self
                .api_usage
                .as_ref()
                .and_then(|usage| usage.output_tokens)
                .is_none()
        {
            self.unmeasured += additional;
        }
    }

    pub(crate) fn query(
        &self,
        request: &Value,
        window: Window,
        (provider, api, thinking): (Backend, Option<&Api>, ThinkingConfig),
    ) -> SessionResponse {
        if provider == Backend::Anthropic && request["detail"] != "summary" {
            SessionResponse::CountContext(Box::new(FullContext {
                snapshot: self.clone(),
                window,
                api: api.cloned(),
                thinking,
            }))
        } else {
            SessionResponse::Context(Ok(self.report(
                &window,
                provider == Backend::Anthropic,
                None,
            )))
        }
    }

    pub(crate) fn terminal_report(
        &self,
        window: &Window,
        anthropic: bool,
        all: bool,
    ) -> TerminalReport {
        let capacity = self.capacity(window.1, window.2, anthropic, None);
        let estimated = self
            .api_usage
            .as_ref()
            .and_then(|usage| total_input(usage, anthropic))
            .is_none();
        let mut report = TerminalReport::new(&capacity, all, false, estimated);
        writeln!(report.body, "\nModel: {}", safe_text(&window.0)).expect("write to String");
        if all {
            report.append_tools(&self.mcp_tools, &self.messages.report()["toolCallsByType"]);
            report.append_memory_files(&self.memory_files);
        }
        report
    }

    pub(super) fn capacity(
        &self,
        max: u32,
        threshold: Option<i64>,
        anthropic: bool,
        counted: Option<Counts>,
    ) -> Capacity {
        let buffer = threshold.map_or(3_000, |value| {
            u64::try_from(i64::from(max).saturating_sub(value)).unwrap_or_default()
        });
        let max = u64::from(max);
        let estimates = Counts {
            prompt: self.prompt_tokens,
            system_tools: self.builtin_tokens,
            mcp_tools: self.mcp_tokens,
            memory: self.memory_tokens,
            messages: self.messages.total(),
        };
        let counts = counted.unwrap_or(estimates);
        let total = if counted.is_some() {
            counts.total()
        } else {
            self.api_usage
                .as_ref()
                .and_then(|usage| {
                    let input = total_input(usage, anthropic)?;
                    Some(
                        input
                            .saturating_add(usage.output_tokens.unwrap_or_default())
                            .saturating_add(self.unmeasured),
                    )
                })
                .unwrap_or_else(|| counts.total())
        };
        Capacity::new(max, total, counts, buffer, threshold.is_some())
    }

    pub(super) fn report(
        &self,
        (model, max, threshold): &Window,
        anthropic: bool,
        counted: Option<Counts>,
    ) -> Value {
        let Capacity {
            max,
            total,
            categories,
        } = self.capacity(*max, *threshold, anthropic, counted);
        let category_json: Vec<_> = categories.iter()
            .filter(|row| row.2 != 0 || row.4 == "free")
            .map(|Category(id,name,tokens,color,kind)| json!({"id":id,"name":name,"tokens":tokens,"color":color,"kind":kind}))
            .collect();
        let api_usage = self.api_usage.as_ref().map(|usage| {
            json!({
                "input_tokens":usage.input_tokens.unwrap_or_default(),
                "output_tokens":usage.output_tokens.unwrap_or_default(),
                "cache_creation_input_tokens":usage.cache_write_input_tokens.unwrap_or_default(),
                "cache_read_input_tokens":usage.cache_read_input_tokens.unwrap_or_default(),
            })
        });
        let mut report = json!({
            "categories":category_json,"totalTokens":total,"maxTokens":max,"rawMaxTokens":max,
            "percentage":percent(total, max),"gridRows":grid(&categories, max),"model":model,
            "memoryFiles":self.memory_files,"mcpTools":self.mcp_tools,"mcpInstructions":[],
            "agents":[],"isAutoCompactEnabled":threshold.is_some(),
            "messageBreakdown":self.messages.report(),"apiUsage":api_usage,
        });
        if let Some(threshold) = threshold {
            report["autoCompactThreshold"] = json!(threshold);
        }
        report
    }
}
