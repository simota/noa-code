use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use noa_code_core::{ToolOutput, async_trait, mcp_tool_server as tool_server};
use noa_code_tools::{PermissionRules, mcp};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::settings::Settings;

#[cfg(test)]
use std::sync::Mutex;

#[cfg(test)]
use noa_code_agent::InstructionSources;
#[cfg(test)]
use noa_code_tools::PermissionMode;

#[cfg(test)]
use crate::tool_selection::Selection;

mod cache;
mod cached_tool;
mod catalog;
mod changes;
mod channel_events;
pub(crate) mod channels;
mod cli;
mod config_files;
mod connection_policy;
mod connector;
mod definition;
pub(crate) mod elicitation;
mod expansion;
mod explicit_servers;
mod headers;
mod http;
mod instructions;
mod menu;
mod model_skills;
mod model_tools;
mod oauth;
mod plugin_reload;
mod policy;
mod profiles;
mod prompts;
mod resources;
pub(crate) mod sdk;
pub(crate) mod search;
mod server_entry;
mod server_names;
mod server_settings;
mod startup;
mod status;
pub(crate) mod tasks;
mod tool_calls;
mod websocket;

pub use catalog::Catalog;
use catalog::ReservedServers;
pub(crate) use catalog::{ProfileAccess, ProfileServers};
pub use changes::ConnectionAttempt;
pub use cli::Command;
pub(crate) use cli::run_tool_server;
use config_files::{config_file, project_config_files};
pub(crate) use config_files::{global_config, place_global_config_in_home};
use connection_policy::ConnectionPolicy;
pub(crate) use connector::validate_registration;
use connector::{RemoteKind, expanded_headers, remote_kind};
#[cfg(test)]
use definition::PluginServer;
use definition::{ConnectionEndpoint, Declaration, Definition, ProjectBlock};
use expansion::{expand, expand_environment, withheld_from_remote_servers};
pub(crate) use explicit_servers::ExplicitServers;
pub(crate) use instructions::project_instructions;
pub(crate) use menu::SlashCommand;
pub(crate) use model_skills::ModelSkills;
pub(crate) use oauth::read_hidden;
pub use plugin_reload::{PluginCacheImpact, PluginReloadMode};
pub(crate) use profiles::ProfileConnections;
use profiles::ProfileReference;
pub(crate) use prompts::ResolvedPrompt;
use server_entry::{Inventory, NO_MCP_URL, ServerEntry};
use server_names::split_server_reference;
pub(crate) use server_names::{reserved_server_name, server_name};
pub use server_settings::ServerSettings;
use server_settings::{PROJECT_ALLOW_ALL, PROJECT_APPROVED, PROJECT_REJECTED, ProjectPreferences};

const TOOL_CONNECTION_WAIT: Duration = Duration::from_secs(10);
const DEFAULT_LOCAL_CONNECTION_BATCH_SIZE: usize = 3;
const DEFAULT_REMOTE_CONNECTION_BATCH_SIZE: usize = 20;
const NAMED_SERVER_MIN_STARTUP_WAIT_MS: u64 = 2_000;
const DEFAULT_UPFRONT_DESCRIPTION_CHARS: usize = 4_096;
const DEFAULT_SEARCH_DESCRIPTION_CHARS: usize = 16_384;
const REMOTE_MESSAGE_LIMIT: usize = 16 * 1024 * 1024;

fn parse_max_mcp_description_length(value: &str) -> Option<usize> {
    (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse::<usize>().ok())
        .flatten()
        .filter(|&limit| limit > 0)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        text.chars().take(max_chars).collect()
    }
}

fn local_connection_batch_size(settings: &Settings) -> usize {
    positive_count(settings, "MCP_SERVER_CONNECTION_BATCH_SIZE")
        .unwrap_or(DEFAULT_LOCAL_CONNECTION_BATCH_SIZE)
}

fn remote_connection_batch_size(settings: &Settings) -> usize {
    positive_count(settings, "MCP_REMOTE_SERVER_CONNECTION_BATCH_SIZE")
        .unwrap_or(DEFAULT_REMOTE_CONNECTION_BATCH_SIZE)
}

fn positive_count(settings: &Settings, key: &str) -> Option<usize> {
    settings
        .model_environment(key)
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|&count| count > 0)
}

pub(crate) fn startup_timeout(settings: &Settings) -> Duration {
    noa_code_tools::mcp::startup_timeout_from(settings.model_environment("MCP_TIMEOUT").as_deref())
}

fn startup_wait_override_ms(settings: &Settings) -> Option<u64> {
    settings
        .model_environment("CLAUDE_CODE_MCP_STARTUP_WAIT_MS")
        .and_then(|value| value.trim().parse::<u64>().ok())
}

#[derive(Clone, Default)]
pub struct Connections {
    pub(crate) peers: Option<Arc<crate::peer_messaging::Session>>,
    inventory: Arc<RwLock<Inventory>>,
    policy: Option<Arc<ConnectionPolicy>>,
    profile_references: Option<Arc<BTreeMap<String, ProfileReference>>>,
    changes: Arc<Notify>,
    reserved: Arc<ReservedServers>,
    pub(crate) held_skills: mcp::HeldSkills,
}

pub(crate) fn show_peers(connections: Option<&Connections>, query: &str) {
    match connections.and_then(|connections| connections.peers.as_ref()) {
        Some(peers) => match peers.listing(query) {
            Ok(listing) => println!("{listing}"),
            Err(error) => eprintln!("Cannot list local sessions: {error}"),
        },
        None => println!("Local session messaging is unavailable."),
    }
}

#[cfg(test)]
pub(crate) const PROFILE_MCP_FIXTURE: &str = r#"
printf '%s\n' "$1" >> started
while IFS= read -r request; do
  id=$(printf '%s\n' "$request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$request" in
    *'"method":"initialize"'*)
      result='{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}' ;;
    *'"method":"tools/list"'*)
      result='{"tools":[{"name":"lookup","description":"Find result","inputSchema":{"type":"object"}}]}' ;;
    *'"method":"tools/call"'*)
      result='{"content":[{"type":"text","text":"scoped result"}]}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

#[cfg(test)]
mod tests;
