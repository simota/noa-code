use serde_json::Value;

use crate::{Image, Pdf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Anthropic,
    OpenAi,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Text(String),
    ModelContext(String),
    Image(Image),
    Pdf(Pdf),
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        call_id: String,
        content: String,
        parts: Vec<ToolResultPart>,
        is_error: bool,
    },
    Opaque {
        provider: Provider,
        raw: Value,
    },
    AdvisorCall {
        raw: Value,
        model: String,
    },
    AdvisorThinkingBinding(AdvisorThinkingBinding),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvisorThinkingBinding {
    pub model: Option<String>,
    pub drop_mismatched: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolResultPart {
    Image(Image),
    Pdf(Pdf),
    Text(String),
    McpServerError,
    Warning(String),
    InvokedSkill(InvokedSkillBody),
}

pub const MAX_RETAINED_SKILL_BYTES: usize = 5_000 * 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvokedSkillBody {
    pub name: String,
    pub body: String,
}

impl InvokedSkillBody {
    pub fn new(name: impl Into<String>, body: &str) -> Self {
        Self {
            name: name.into(),
            body: body[..body.floor_char_boundary(MAX_RETAINED_SKILL_BYTES.min(body.len()))]
                .to_owned(),
        }
    }
}

impl ToolResultPart {
    pub fn warning(&self) -> Option<&str> {
        match self {
            Self::Warning(warning) => Some(warning),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub role: Role,
    pub blocks: Vec<Block>,
}

impl Message {
    pub fn has_user_input(&self) -> bool {
        self.role == Role::User
            && self
                .blocks
                .iter()
                .any(|block| matches!(block, Block::Text(_) | Block::Image(_) | Block::Pdf(_)))
    }

    pub fn has_user_text(&self) -> bool {
        self.role == Role::User
            && self
                .blocks
                .iter()
                .any(|block| matches!(block, Block::Text(_)))
    }
}
