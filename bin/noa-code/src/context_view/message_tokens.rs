use std::collections::BTreeMap;

use noa_code_core::{Block, Message, Role, ToolResultPart};
use serde_json::{Value, json};

use super::estimate;

#[derive(Clone, Default)]
pub(super) struct MessageTokens {
    assistant: u64,
    user: u64,
    tool_call: u64,
    tool_result: u64,
    images: u64,
    other: u64,
    call_names: BTreeMap<String, String>,
    tools: BTreeMap<String, (u64, u64)>,
}

impl MessageTokens {
    pub(super) fn total(&self) -> u64 {
        self.assistant + self.user + self.tool_call + self.tool_result + self.images + self.other
    }

    pub(super) fn push(&mut self, message: &Message) -> u64 {
        let before = self.total();
        for block in &message.blocks {
            match block {
                Block::Text(text) => {
                    let row = match message.role {
                        Role::User => &mut self.user,
                        Role::Assistant => &mut self.assistant,
                    };
                    *row += estimate(text.len());
                }
                Block::ModelContext(text) => self.other += estimate(text.len()),
                Block::ToolCall { id, name, input } => {
                    let count = estimate(id.len() + name.len() + input.to_string().len());
                    self.tool_call += count;
                    self.call_names.insert(id.clone(), name.clone());
                    self.tools.entry(name.clone()).or_default().0 += count;
                }
                Block::ToolResult {
                    call_id,
                    content,
                    parts,
                    ..
                } => {
                    let mut count = estimate(content.len() + call_id.len());
                    for part in parts {
                        match part {
                            ToolResultPart::Text(text) => count += estimate(text.len()),
                            ToolResultPart::Image(_) | ToolResultPart::Pdf(_) => {
                                self.images += 1_000
                            }
                            ToolResultPart::McpServerError
                            | ToolResultPart::Warning(_)
                            | ToolResultPart::InvokedSkill(_) => {}
                        }
                    }
                    self.tool_result += count;
                    if let Some(name) = self.call_names.remove(call_id) {
                        self.tools.entry(name).or_default().1 += count;
                    }
                }
                Block::Image(_) => self.images += 1_000,
                Block::Pdf(_) => self.images += 1_000,
                Block::Opaque { raw, .. } | Block::AdvisorCall { raw, .. } => {
                    self.other += estimate(
                        raw["thinking"]
                            .as_str()
                            .or_else(|| raw["content"].as_str())
                            .map_or(0, str::len),
                    );
                }
                Block::AdvisorThinkingBinding(_) => {}
            }
        }
        self.total() - before
    }

    pub(super) fn report(&self) -> Value {
        let tools: Vec<_> = self
            .tools
            .iter()
            .map(|(name, (call, result))| {
                json!({"name":name,"callTokens":call,"resultTokens":result})
            })
            .collect();
        let attachments = (self.images != 0)
            .then(|| json!({"name":"image","tokens":self.images}))
            .into_iter()
            .collect::<Vec<_>>();
        json!({
            "toolCallTokens":self.tool_call, "toolResultTokens":self.tool_result,
            "attachmentTokens":self.images, "assistantMessageTokens":self.assistant,
            "userMessageTokens":self.user, "redirectedContextTokens":0,
            "unattributedTokens":self.other, "toolCallsByType":tools, "attachmentsByType":attachments,
        })
    }
}
