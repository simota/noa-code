use std::sync::{Arc, RwLock};

use noa_code_core::{TokenUsage, Tool, ToolSpec};

mod capacity;
mod full_context;
mod measure;
mod message_tokens;
mod snapshot;
mod terminal;
#[cfg(test)]
mod tests;
mod view;

pub(crate) use full_context::FullContext;
pub(crate) use snapshot::Snapshot;
pub(crate) use terminal::{TerminalGrid, TerminalReport};
pub(crate) use view::View;

pub(crate) type Live = Arc<RwLock<Snapshot>>;
pub(crate) type Window = (String, u32, Option<i64>);

pub(crate) fn estimate(bytes: usize) -> u64 {
    bytes.div_ceil(4) as u64
}

fn mcp_server(tool: &str) -> Option<&str> {
    tool.strip_prefix("mcp__")?
        .split_once("__")
        .map(|(server, _)| server)
}

pub(crate) fn available_specs(tools: &[Box<dyn Tool>]) -> impl Iterator<Item = ToolSpec> {
    tools
        .iter()
        .filter(|tool| tool.available())
        .map(|tool| tool.spec())
}

pub(crate) fn total_input(usage: &TokenUsage, anthropic: bool) -> Option<u64> {
    usage.input_tokens.map(|input| {
        if anthropic {
            input
                .saturating_add(usage.cache_read_input_tokens.unwrap_or_default())
                .saturating_add(usage.cache_write_input_tokens.unwrap_or_default())
        } else {
            input
        }
    })
}
