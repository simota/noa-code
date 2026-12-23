use std::collections::VecDeque;
use std::error::Error;
use std::io::{self, ErrorKind};
use std::time::Duration;

use noa_code_core::sse::{SseDecoder, SseEvent};
use noa_code_tools::mcp::{MessageTooLarge, transient_disconnect};
use reqwest::header::{CONTENT_TYPE, HeaderValue};
use reqwest::{RequestBuilder, Response, Url};
use serde_json::Value;

use crate::mcp::REMOTE_MESSAGE_LIMIT;

use super::{SSE, endpoint};

pub(super) fn legacy_endpoint(url: &Url, value: &str) -> io::Result<Url> {
    let url_from_event = url
        .join(value)
        .map_err(|_| invalid("Invalid MCP SSE POST endpoint"))?;
    let endpoint = endpoint(url_from_event.as_str()).map_err(invalid)?;
    if endpoint.origin() != url.origin() {
        return Err(invalid("MCP SSE POST endpoint has a different origin"));
    }
    Ok(endpoint)
}

pub(super) fn session_header(header: &HeaderValue) -> io::Result<HeaderValue> {
    if header.is_empty()
        || !header
            .as_bytes()
            .iter()
            .all(|byte| (0x21..=0x7e).contains(byte))
    {
        return Err(invalid("Invalid MCP HTTP session ID"));
    }
    let mut session = header.clone();
    session.set_sensitive(true);
    Ok(session)
}

pub(super) fn content_type(response: &Response) -> &str {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
}

pub(super) struct EventStream {
    response: Response,
    pub(super) decoder: SseDecoder,
    events: VecDeque<Result<SseEvent, noa_code_core::ModelError>>,
    pub(super) previous_event_id: Option<String>,
    pub(super) previous_retry: Option<u64>,
}

impl EventStream {
    pub(super) fn new(response: Response) -> io::Result<Self> {
        if !content_type(&response).eq_ignore_ascii_case(SSE) {
            return Err(invalid("MCP server did not return an SSE stream"));
        }
        Ok(Self {
            response,
            decoder: SseDecoder::default(),
            events: VecDeque::new(),
            previous_event_id: None,
            previous_retry: None,
        })
    }

    pub(super) async fn next(&mut self) -> io::Result<Option<SseEvent>> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return event
                    .map(Some)
                    .map_err(|_| invalid("Malformed MCP SSE message"));
            }
            let Some(chunk) = self.response.chunk().await.map_err(http_error)? else {
                return Ok(None);
            };
            self.events.extend(
                self.decoder
                    .push_bounded(&chunk, REMOTE_MESSAGE_LIMIT)
                    .ok_or_else(message_too_large)?,
            );
        }
    }

    pub(super) async fn read_message(&mut self) -> io::Result<Value> {
        while let Some(event) = self.next().await? {
            if event.event == "message" && !event.data.trim().is_empty() {
                return parse_message(event.data.as_bytes());
            }
        }
        Err(io::Error::new(
            ErrorKind::UnexpectedEof,
            "MCP SSE stream closed before a response",
        ))
    }
}

pub(super) async fn read_json(response: &mut Response) -> io::Result<Value> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(http_error)? {
        if chunk.len() > REMOTE_MESSAGE_LIMIT.saturating_sub(bytes.len()) {
            return Err(message_too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    parse_message(&bytes)
}

fn message_too_large() -> io::Error {
    io::Error::new(
        ErrorKind::InvalidData,
        MessageTooLarge("MCP HTTP message exceeds 16 MiB"),
    )
}

pub(super) fn parse_message(bytes: &[u8]) -> io::Result<Value> {
    serde_json::from_slice(bytes).map_err(|_| invalid("MCP HTTP server returned invalid JSON"))
}

pub(super) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

pub(super) async fn send_until_response(
    request: RequestBuilder,
    limit: Duration,
) -> io::Result<Response> {
    tokio::time::timeout(limit, request.send())
        .await
        .map_err(|_| io::Error::new(ErrorKind::TimedOut, "MCP HTTP request timed out"))?
        .map_err(http_error)
}

pub(super) async fn send_reply(request: RequestBuilder, limit: Duration) -> io::Result<()> {
    send_until_response(request, limit)
        .await?
        .error_for_status()
        .map_err(http_error)?;
    Ok(())
}

pub(super) fn http_error(error: reqwest::Error) -> io::Error {
    if error.is_timeout() {
        return io::Error::new(ErrorKind::TimedOut, "MCP HTTP request timed out");
    }
    let wire_error = std::iter::successors(error.source(), |&cause| cause.source())
        .filter_map(|cause| cause.downcast_ref::<io::Error>())
        .find(|error| transient_disconnect(error));
    let kind = wire_error.map_or_else(
        || {
            if error.is_body() || (error.is_request() && !error.is_connect()) {
                ErrorKind::ConnectionReset
            } else {
                ErrorKind::Other
            }
        },
        io::Error::kind,
    );
    io::Error::new(kind, "MCP HTTP transport failed")
}
