use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::sync::Arc;
use std::time::Duration;

use noa_code_tools::mcp::{
    Connector, IoFuture, ReconnectMode, Transport, http_request_timeout, probe_modern_protocol,
};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Url};

use super::{headers::Helper, oauth};

mod connection;
mod listeners;
mod wire;

use connection::HttpConnection;

const SESSION: &str = "mcp-session-id";
const VERSION: &str = "mcp-protocol-version";
const LAST_EVENT_ID: &str = "last-event-id";
const MCP_METHOD: &str = "mcp-method";
const MCP_NAME: &str = "mcp-name";
const SSE: &str = "text/event-stream";
const JSON: &str = "application/json";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Http,
    Sse,
}

#[derive(Clone)]
pub(super) struct Remote {
    http: Client,
    url: Url,
    headers: HeaderMap,
    kind: Kind,
    helper: Option<Arc<Helper>>,
    oauth: Option<oauth::Entry>,
    response_timeout: Duration,
}

impl Remote {
    pub(super) fn new(
        kind: Kind,
        url: &str,
        headers: impl IntoIterator<Item = (String, String)>,
        timeout: Option<u64>,
    ) -> Result<Self, String> {
        let url = endpoint(url)?;
        let mut custom = HeaderMap::new();
        for (name, value) in headers {
            let name = header_name(&name)?;
            let mut value = HeaderValue::from_str(&value)
                .map_err(|_| format!("Invalid MCP HTTP header value for {name}"))?;
            value.set_sensitive(true);
            custom.insert(name, value);
        }
        let mut builder = Client::builder().redirect(reqwest::redirect::Policy::none());
        if url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }) {
            builder = builder.no_proxy();
        }
        let http = builder
            .build()
            .map_err(|_| "Cannot initialize MCP HTTP client")?;
        Ok(Self {
            http,
            url,
            headers: custom,
            kind,
            helper: None,
            oauth: None,
            response_timeout: http_request_timeout(timeout),
        })
    }

    pub(super) fn with_helper(mut self, helper: Option<Arc<Helper>>) -> Self {
        self.helper = helper;
        self
    }

    pub(super) fn with_oauth(mut self, oauth: Option<oauth::Entry>) -> Self {
        self.oauth = oauth;
        self
    }

    pub(super) async fn sign_in(
        &self,
        entry: &oauth::Entry,
        options: oauth::Options,
        no_browser: bool,
    ) -> Result<bool, String> {
        oauth::login(
            entry,
            &self.url,
            self.kind,
            self.oauth_headers().await?,
            options,
            no_browser,
        )
        .await
    }

    pub(super) async fn oauth_headers(&self) -> Result<HeaderMap, String> {
        self.with_configured_headers()
            .await
            .map(|connection| connection.remote.headers)
            .map_err(|error| error.to_string())
    }

    fn connection(&self) -> HttpConnection {
        HttpConnection {
            remote: self.clone(),
            post_url: self.url.clone(),
            session: None,
            protocol: None,
            incoming: None,
            outer_response: None,
            legacy: false,
            notifications: None,
            listener: None,
            used_helper_auth: false,
            used_oauth: false,
        }
    }

    async fn with_configured_headers(&self) -> io::Result<HttpConnection> {
        let mut connection = self.connection();
        if let Some(helper) = &self.helper
            && let Some(headers) = helper.resolve().await?
        {
            connection.used_helper_auth = headers.contains_key(AUTHORIZATION);
            connection.remote.headers.extend(headers);
        }
        Ok(connection)
    }

    async fn authorized_connection(&self) -> io::Result<HttpConnection> {
        let mut connection = self.with_configured_headers().await?;
        if !connection.remote.headers.contains_key(AUTHORIZATION)
            && let Some(entry) = &self.oauth
            && let Some(value) = entry.authorization(&connection.remote.headers).await?
        {
            connection.remote.headers.insert(AUTHORIZATION, value);
            connection.used_oauth = true;
        }
        Ok(connection)
    }
}

impl Connector for Remote {
    fn modern_protocol_probe(&self) -> bool {
        self.kind == Kind::Http && probe_modern_protocol()
    }

    fn reconnect_mode(&self) -> ReconnectMode {
        ReconnectMode::Http
    }

    fn retries_unanswered_tool_calls(&self) -> bool {
        self.kind == Kind::Http
    }

    fn task_identity(&self) -> Option<u64> {
        if self.kind != Kind::Http {
            return None;
        }
        let mut identity = DefaultHasher::new();
        let mut headers: Vec<_> = self
            .headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_bytes()))
            .collect();
        headers.sort_unstable();
        (
            "http",
            self.url.as_str(),
            headers,
            self.response_timeout,
            self.helper.as_deref().map(Helper::task_identity),
        )
            .hash(&mut identity);
        if let Some(login) = self.oauth.as_ref().and_then(oauth::Entry::login_identity) {
            login.hash(&mut identity);
        }
        Some(identity.finish())
    }

    fn can_refresh_initial_authentication(&self) -> bool {
        (self.helper.is_some() || self.oauth.is_some()) && !self.headers.contains_key(AUTHORIZATION)
    }

    fn open(&self) -> IoFuture<'_, Box<dyn Transport>> {
        Box::pin(async {
            let mut connection = self.authorized_connection().await?;
            if self.kind == Kind::Sse {
                connection.open_legacy().await?;
            }
            Ok(Box::new(connection) as Box<dyn Transport>)
        })
    }
}

pub(super) fn endpoint(value: &str) -> Result<Url, &'static str> {
    let url = Url::parse(value).map_err(|_| "Invalid MCP server URL")?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("MCP server URL must use HTTP or HTTPS without userinfo or a fragment");
    }
    Ok(url)
}

pub(super) fn header_name(value: &str) -> Result<HeaderName, &'static str> {
    let name =
        HeaderName::from_bytes(value.as_bytes()).map_err(|_| "Invalid MCP HTTP header name")?;
    if matches!(
        name.as_str(),
        "accept"
            | "content-type"
            | "host"
            | "content-length"
            | "connection"
            | "transfer-encoding"
            | SESSION
            | VERSION
            | LAST_EVENT_ID
            | MCP_METHOD
            | MCP_NAME
    ) || name.as_str().starts_with("mcp-param-")
    {
        return Err("Cannot override an MCP transport header");
    }
    Ok(name)
}

#[cfg(test)]
mod tests;
