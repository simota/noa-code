use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

use serde_json::Value;

use super::{ChannelListener, IoFuture, ListSubscription, ServerNotifications};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReconnectMode {
    Manual,
    Stdio,
    Http,
    WebSocket,
}

pub fn transient_disconnect(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::NotConnected
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::TimedOut
    )
}

pub trait Connector: Send + Sync {
    fn open(&self) -> IoFuture<'_, Box<dyn Transport>>;
    fn modern_protocol_probe(&self) -> bool {
        false
    }
    fn task_identity(&self) -> Option<u64> {
        None
    }
    fn reconnect_mode(&self) -> ReconnectMode {
        ReconnectMode::Manual
    }
    fn channel_listener(&self) -> Option<ChannelListener> {
        None
    }
    fn retries_unanswered_tool_calls(&self) -> bool {
        false
    }
    fn can_refresh_initial_authentication(&self) -> bool {
        false
    }
    fn tools_only(&self) -> bool {
        false
    }
    fn omit_tool_prefix(&self) -> bool {
        false
    }
    fn cancelable_requests(&self) -> bool {
        false
    }
    fn tool_policy(&self, _name: &str) -> ToolPolicy {
        ToolPolicy::Default
    }
    fn approve_tool<'a>(
        &'a self,
        _name: &'a str,
        _input: &'a Value,
    ) -> Option<IoFuture<'a, Value>> {
        None
    }
}

pub fn probe_modern_protocol() -> bool {
    std::env::var("MCP_PROTOCOL_NEGOTIATION").as_deref() == Ok("auto")
        && std::env::var("MCP_SDK_GENERATION").as_deref() != Ok("v1")
}

#[derive(Clone, Copy)]
pub enum ToolPolicy {
    Default,
    Ask,
    Deny,
}

pub trait Transport: Send {
    fn send(&mut self, message: Value) -> IoFuture<'_, ()>;
    fn fork(&self) -> Option<Box<dyn Transport>> {
        None
    }
    fn supports_tool_headers(&self) -> bool {
        false
    }
    fn send_with_tool_headers(
        &mut self,
        message: Value,
        _headers: Vec<(String, String)>,
    ) -> IoFuture<'_, ()> {
        self.send(message)
    }
    fn receive(&mut self) -> IoFuture<'_, Value>;
    fn raise_response_limit(&self, _bytes: usize) -> Option<ResponseLimit> {
        None
    }
    fn can_receive_while_responding(&self) -> bool {
        false
    }
    fn set_protocol(&mut self, _protocol: &'static str) {}
    fn set_notifications(&mut self, _notifications: ServerNotifications) {}
    fn subscribe_lists(&mut self, _subscription: ListSubscription) -> IoFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn retry_discovery_in_place(&self, _error: &io::Error) -> bool {
        false
    }
    fn close_response_stream(&mut self) -> bool {
        false
    }
    fn begin_nested_request(&mut self) -> bool {
        false
    }
    fn end_nested_request(&mut self) {}
}

pub struct ResponseLimit {
    pub(super) active: Arc<AtomicUsize>,
    pub(super) previous: usize,
}

impl Drop for ResponseLimit {
    fn drop(&mut self) {
        self.active.store(self.previous, AtomicOrdering::Release);
    }
}

tokio::task_local! {
    pub(super) static MCP_HOOK_REQUEST: ();
}

pub fn hook_request_active() -> bool {
    MCP_HOOK_REQUEST.try_with(|()| ()).is_ok()
}
