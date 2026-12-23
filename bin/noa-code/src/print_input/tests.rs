use std::path::Path;

use noa_code_agent::{FileCheckpointRef, Interrupt};
use noa_code_core::Block;
use noa_code_tools::{ContextFiles, PermissionRules};
use serde_json::json;

use super::background::next_usage_report;
use super::*;
use crate::agent_profiles;
use crate::settings::DirectorySettings;

mod background;
mod control;
mod frames;
mod model_switch;
mod queueing;
mod running;

async fn no_session_control(_: &Value) -> SessionResponse {
    unreachable!("test stream has no session control request")
}
