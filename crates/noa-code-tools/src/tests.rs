use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolOutput};
use serde_json::json;

use super::*;
use crate::search::{GREP_MAX_CHARS, GREP_MAX_MATCHES};

fn cx(dir: &Path) -> ToolContext {
    ToolContext {
        cwd: dir.to_path_buf(),
    }
}

fn unrestricted_bash() -> Bash {
    Bash::new(PermissionMode::Full, |_| false, ProtectedPaths::default())
}

mod bash_sandbox;
mod bash_snapshots;
mod bash_tool;
mod read_tool;
mod search_tools;
