use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::Interrupt;
use noa_code_core::ToolOutput;

use crate::{background_tasks::Tasks, tui};

mod agent_bash;
mod background_key;
mod capture;
mod completion;
mod directory;
mod display;
mod foreground;
mod monitor;
mod plugin_monitors;
pub(crate) mod process;
#[cfg(test)]
mod tests;
mod transcript;
mod websocket;

pub(crate) use agent_bash::{AgentBash, BackgroundLimits};
pub(crate) use background_key::BackgroundKey;
use capture::Capture;
pub(crate) use completion::path_completions;
use display::Display;
pub(crate) use foreground::run;
pub(crate) use monitor::Monitor;
use monitor::start_command_monitor;
pub(crate) use plugin_monitors::PluginMonitors;
pub(crate) use process::run as run_process_worker;
pub(crate) use transcript::{
    awaiting_response, output_blocks, recorded_command, recorded_commands, unescape,
};
pub(crate) use websocket::ProxySettings;

pub(crate) fn command(input: &str) -> Option<&str> {
    input.trim().strip_prefix('!').map(str::trim_start)
}
