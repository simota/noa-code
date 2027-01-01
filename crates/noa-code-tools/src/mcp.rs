use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::Ordering as AtomicOrdering;

use serde_json::{Value, json};

mod background;
mod channels;
mod connection;
mod control;
mod discovery;
mod elicitation;
mod errors;
mod exchange;
mod incoming;
mod inventory;
mod notifications;
mod output;
mod progress;
mod prompts;
mod requests;
mod resources;
mod responses;
mod roots;
mod round_trip;
mod server;
mod skills;
mod stdio;
mod stdio_process;
mod tasks;
mod timeouts;
mod tool;
mod tool_headers;
mod tool_schema;
mod transport;
pub use background::{BackgroundCalls, BackgroundWork, RunningTool, ServerTask, TaskMode};
pub use channels::{
    ChannelEvent, ChannelListener, ChannelPermission, ChannelRelay, PermissionFields,
};
use connection::{Connection, WireRequest};
pub use control::{ConnectionControl, RecoveryStatus};
pub use discovery::Discovered;
pub use elicitation::{
    ElicitationForm, ElicitationHandler, ElicitationMode, ElicitationNotifications,
    ElicitationRequest, ElicitationResponse, RequiredUrlPrompt, RequiredUrlResponse,
    UrlCompletions,
};
use errors::{AbortedToolCall, UnansweredToolCall};
pub use errors::{
    AuthenticationAction, AuthenticationError, ExpiredHttpSession, HeaderMismatch, HttpStatusError,
    MessageTooLarge,
};
use exchange::next_ready;
pub use incoming::IncomingMessages;
pub use notifications::{
    InventoryVersions, ListSubscription, ServerNotifications, ServerReply, SubscriptionMessage,
    respond_to_server,
};
pub use prompts::Prompt;
use prompts::image_block;
use requests::RequestOrigin;
pub use resources::{LIST_RESOURCES, READ_RESOURCE, Resources, resource_tools, valid_resource_uri};
pub use responses::{ResponseLane, ResponseRouter, RoutedTransport};
pub use roots::WorkspaceRoots;
use round_trip::InputRound;
use server::Server;
pub use skills::{
    HeldSkills, Skill, SkillApproval, SkillApprovalPolicy, SkillPublication,
    SkillPublicationObserver, SkillSource, sha256, valid_skill_uri,
};
pub use stdio::StdioConfig;
pub use stdio_process::{StdioShutdown, shutdown_stdio};
use timeouts::{
    env_millis, startup_timeout, stopped_tool_call, tool_idle_timeout, wait_for_deadline,
};
pub use timeouts::{http_request_timeout, startup_timeout_from};
use tool::{CallFailure, RpcError, strip_reserved_meta};
pub use tool::{McpTool, remote_tool_available};
use tool_headers::ToolHeaders;
pub use tool_schema::model_tool_spec;
use transport::MCP_HOOK_REQUEST;
pub use transport::{
    Connector, ReconnectMode, ResponseLimit, ToolPolicy, Transport, hook_request_active,
    probe_modern_protocol, transient_disconnect,
};

const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
pub const MODERN_PROTOCOL: &str = "2026-07-28";
const PROTOCOL_VERSION_META: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_INFO_META: &str = "io.modelcontextprotocol/clientInfo";
const CLIENT_CAPABILITIES_META: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_INFO_META: &str = "io.modelcontextprotocol/serverInfo";
const FRAME_LIMIT: usize = 2 * 1024 * 1024;
const LIST_LIMIT: usize = 512;
const PENDING_SERVER_REQUEST_LIMIT: usize = 16;
const MAX_SERVER_INSTRUCTIONS_BYTES: usize = FRAME_LIMIT;

pub type IoFuture<'a, T> = Pin<Box<dyn Future<Output = io::Result<T>> + Send + 'a>>;

pub fn qualified_name(server: &str, tool: &str) -> String {
    format!("mcp__{server}__{tool}")
}

pub use noa_code_core::valid_mcp_name as valid_name;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn modern_request(id: u64, method: &str, mut params: Value, capabilities: Value) -> Value {
    let meta = &mut params["_meta"];
    meta[PROTOCOL_VERSION_META] = json!(MODERN_PROTOCOL);
    meta[CLIENT_INFO_META] = json!({"name":"noa-code","version":env!("CARGO_PKG_VERSION")});
    meta[CLIENT_CAPABILITIES_META] = capabilities;
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn rpc(result: Result<Value, RpcError>) -> io::Result<Value> {
    result.map_err(|error| {
        io::Error::other(format!(
            "MCP server returned JSON-RPC error {}",
            error.code()
        ))
    })
}

fn aborted_tool_call(error: &io::Error) -> Option<&AbortedToolCall> {
    error.get_ref()?.downcast_ref()
}

#[cfg(test)]
mod tests;
