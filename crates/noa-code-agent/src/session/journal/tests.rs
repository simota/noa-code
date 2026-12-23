use std::path::Path;

use noa_code_core::{Block, Message, Role};

use crate::session::SessionConfig;

mod compaction;
mod metadata;
mod plan;
mod save;
mod selection;
mod timing;
mod tool_batch;
mod usage;

fn config(cwd: &Path) -> SessionConfig {
    SessionConfig {
        cwd: cwd.into(),
        provider: "anthropic".into(),
        model: "mock".into(),
        effort: "high".into(),
        permissions: "read-only".into(),
        compaction: true,
        system: "context".into(),
        agent: None,
    }
}

fn message(role: Role, text: &str) -> Message {
    Message {
        role,
        blocks: vec![Block::Text(text.into())],
    }
}
