use noa_code_agent::{InstructionSources, Observer};
use noa_code_tools::ClaudePermissionMode;
use serde_json::json;

use super::*;

mod catalog;
mod clients;
mod compaction;
mod fast_mode;
mod picker;
mod working;
