use serde_json::Value;

use crate::{Block, InvokedSkillBody, ToolResultPart};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOutput {
    pub content: String,
    pub parts: Box<[ToolResultPart]>,
    pub is_error: bool,
    pub plan_update: Option<Box<PlanUpdate>>,
    pub disposition: ToolDisposition,
    pub diagnostics: Option<Box<ToolDiagnostics>>,
    pub line_changes: FileLineChanges,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileLineChanges {
    pub added: u64,
    pub removed: u64,
}

impl FileLineChanges {
    pub fn accumulate(&mut self, changes: Self) {
        self.added = self.added.saturating_add(changes.added);
        self.removed = self.removed.saturating_add(changes.removed);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolDiagnostics {
    pub summary: String,
    pub details: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolDisposition {
    Completed(Option<Value>),
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanUpdate {
    Draft(String),
    Mode(String),
    Approved(Box<ApprovedPlan>),
    Reset(Box<ApprovedPlan>),
}

pub const MAX_PLAN_BYTES: usize = 64 * 1024;

pub const TOOL_RESULT_MAX_CHARS: usize = 80_000;

pub type PlanDraftCheckpoint<'a> = dyn FnMut(&str) -> std::io::Result<()> + Send + 'a;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedPlan {
    pub text: String,
    pub permission_mode: String,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            parts: Box::default(),
            is_error: false,
            plan_update: None,
            disposition: ToolDisposition::Completed(None),
            diagnostics: None,
            line_changes: FileLineChanges::default(),
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            is_error: true,
            ..Self::ok(content)
        }
    }

    pub fn rejected(content: impl Into<String>) -> Self {
        Self {
            disposition: ToolDisposition::Rejected,
            ..Self::error(content)
        }
    }

    pub fn with_response(mut self, response: Value) -> Self {
        self.disposition = ToolDisposition::Completed(Some(response));
        self
    }

    pub fn with_invoked_skill(mut self, name: impl Into<String>) -> Self {
        let mut parts = self.parts.into_vec();
        parts.push(ToolResultPart::InvokedSkill(InvokedSkillBody::new(
            name,
            &self.content,
        )));
        self.parts = parts.into_boxed_slice();
        self
    }

    pub fn into_block(self, call_id: String) -> Block {
        Block::ToolResult {
            call_id,
            content: self.content,
            parts: self.parts.into_vec(),
            is_error: self.is_error,
        }
    }

    pub fn bounded(mut self, max_chars: usize) -> Self {
        let total = self.content.chars().count();
        if total <= max_chars {
            return self;
        }
        let notice = |omitted: usize| {
            format!(
                "\n[{omitted} of {total} characters omitted: one tool result may hold at most {max_chars}. \
                Request a smaller part, such as a line range, a narrower search or filtered command output.]\n"
            )
        };
        let room = max_chars.saturating_sub(notice(total).chars().count());
        let head = room * 3 / 4;
        let tail = room - head;
        let head_end = char_offset(&self.content, head);
        let tail_start = char_offset(&self.content, total - tail);
        self.content = format!(
            "{}{}{}",
            &self.content[..head_end],
            notice(total - head - tail),
            &self.content[tail_start..]
        );
        self
    }
}

fn char_offset(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(offset, _)| offset)
}

#[cfg(test)]
mod tests;
