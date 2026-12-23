use std::path::Path;

use noa_code_core::{Block, Message, Role};

use super::SessionConfig;

mod files;
mod save;
mod wire;

fn config(dir: &Path) -> SessionConfig {
    SessionConfig {
        cwd: dir.into(),
        provider: "anthropic".into(),
        model: "mock".into(),
        effort: "high".into(),
        permissions: "workspace-write".into(),
        compaction: true,
        system: "context".into(),
        agent: None,
    }
}

fn text(role: Role, text: &str) -> Message {
    Message {
        role,
        blocks: vec![Block::Text(text.into())],
    }
}
