use std::time::Duration;

use noa_code_tools::lsp::ServerConfig as Config;

mod feedback;
mod servers;
mod source;
mod state;
#[cfg(test)]
mod tests;
mod tool;
mod wire;

use servers::Server;
pub(crate) use servers::{Servers, WorktreeLease, plugin_has_server};
use source::Source;
use state::State;
pub(crate) use tool::LanguageTool;

pub(crate) const NAME: &str = "LSP";

fn timeout(value: Option<u64>) -> Duration {
    Duration::from_millis(value.unwrap_or(60_000))
}
