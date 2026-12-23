use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthenticationAction {
    Authenticate,
    InsufficientScope,
    HelperRejected,
    RefreshHelper,
    RefreshOAuth,
}

#[derive(Debug)]
pub struct AuthenticationError {
    pub http_status: u16,
    pub action: AuthenticationAction,
    pub scope: Option<String>,
}

impl std::fmt::Display for AuthenticationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let detail = match self.action {
            AuthenticationAction::Authenticate => "MCP server requires authentication",
            AuthenticationAction::InsufficientScope => {
                formatter.write_str("MCP server needs additional permissions")?;
                if let Some(scope) = &self.scope {
                    write!(formatter, " (scope: {scope:?})")?;
                }
                return formatter.write_str(" · Run /mcp to re-authenticate");
            }
            AuthenticationAction::RefreshOAuth => "MCP server rejected the OAuth access token",
            _ => "MCP server rejected the headersHelper credential",
        };
        write!(formatter, "{detail} (HTTP {})", self.http_status)
    }
}

impl std::error::Error for AuthenticationError {}

impl AuthenticationError {
    pub fn insufficient_scope(scope: Option<String>) -> io::Error {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            Self {
                http_status: 403,
                action: AuthenticationAction::InsufficientScope,
                scope,
            },
        )
    }

    pub fn requires_sign_in(&self) -> bool {
        matches!(
            self.action,
            AuthenticationAction::Authenticate | AuthenticationAction::InsufficientScope
        )
    }

    pub(super) fn from_io(error: &io::Error) -> Option<&Self> {
        error.get_ref()?.downcast_ref()
    }
}

#[derive(Debug)]
pub struct ExpiredHttpSession;

impl std::fmt::Display for ExpiredHttpSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MCP HTTP session expired")
    }
}

impl std::error::Error for ExpiredHttpSession {}

#[derive(Debug)]
pub struct HttpStatusError(pub u16);

impl std::fmt::Display for HttpStatusError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "MCP server returned HTTP {}", self.0)
    }
}

impl std::error::Error for HttpStatusError {}

#[derive(Debug)]
pub struct HeaderMismatch;

impl HeaderMismatch {
    pub const CODE: i64 = -32020;
}

impl std::fmt::Display for HeaderMismatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MCP HTTP request headers were rejected (-32020)")
    }
}

impl std::error::Error for HeaderMismatch {}

#[derive(Debug)]
pub(super) struct AbortedToolCall {
    pub(super) stopped: bool,
    pub(super) cancelled: bool,
}

impl std::fmt::Display for AbortedToolCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(if self.stopped {
            "MCP tool call stopped. No result will be delivered."
        } else {
            "MCP tool call timed out waiting for a response or progress"
        })
    }
}

impl std::error::Error for AbortedToolCall {}

#[derive(Debug)]
pub(super) struct UnansweredToolCall(pub(super) String);

impl std::fmt::Display for UnansweredToolCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "MCP server {:?} connection closed before the tool call was answered. The tool may have run: check whether it did before running it again.",
            self.0
        )
    }
}

impl std::error::Error for UnansweredToolCall {}

#[derive(Debug)]
pub struct MessageTooLarge(pub &'static str);

impl std::fmt::Display for MessageTooLarge {
    fn fmt(&self, format: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        format.write_str(self.0)
    }
}

impl std::error::Error for MessageTooLarge {}
