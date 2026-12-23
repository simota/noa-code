use std::path::Path;

use noa_code_tools::mcp;
use serde_json::Value;

use super::definition::Definition;
use super::{headers, http, oauth, websocket};

#[derive(Clone, Copy)]
pub(super) enum RemoteKind {
    Http(http::Kind),
    WebSocket,
}

impl RemoteKind {
    pub(super) fn endpoint(self, url: &str) -> Result<reqwest::Url, &'static str> {
        match self {
            Self::Http(_) => http::endpoint(url),
            Self::WebSocket => websocket::endpoint(url),
        }
    }

    pub(super) fn header_name(
        self,
        name: &str,
    ) -> Result<reqwest::header::HeaderName, &'static str> {
        match self {
            Self::Http(_) => http::header_name(name),
            Self::WebSocket => websocket::header_name(name),
        }
    }
}

pub(super) fn remote_kind(value: &Value) -> Result<Option<RemoteKind>, &'static str> {
    match value.get("type") {
        None if value.get("url").is_some() => {
            Err("Specify an MCP transport for definitions with a URL")
        }
        None => Ok(None),
        Some(kind) => match kind.as_str() {
            Some("stdio") => Ok(None),
            Some("http" | "streamable-http") => Ok(Some(RemoteKind::Http(http::Kind::Http))),
            Some("sse") => Ok(Some(RemoteKind::Http(http::Kind::Sse))),
            Some("ws") => Ok(Some(RemoteKind::WebSocket)),
            _ => Err("Unsupported MCP transport"),
        },
    }
}

fn remote_headers(value: &Value) -> Result<Vec<(&str, &str)>, &'static str> {
    let Some(headers) = value.get("headers") else {
        return Ok(Vec::new());
    };
    headers
        .as_object()
        .ok_or("MCP HTTP headers must be a JSON object")?
        .iter()
        .map(|(name, value)| {
            let value = value.as_str().ok_or("MCP header values must be strings")?;
            Ok((name.as_str(), value))
        })
        .collect()
}

pub(super) fn expanded_headers(definition: &Definition) -> Result<Vec<(String, String)>, String> {
    remote_headers(&definition.value)?
        .into_iter()
        .map(|(name, value)| Ok((name.to_owned(), definition.expand(value, true)?)))
        .collect()
}

pub(super) fn stdio_config(value: &Value) -> Result<mcp::StdioConfig, &'static str> {
    let config: mcp::StdioConfig =
        serde_json::from_value(value.clone()).map_err(|_| "Invalid MCP stdio configuration")?;
    if config.command.trim().is_empty() {
        return Err("MCP command is empty");
    }
    Ok(config)
}

pub(crate) fn validate_registration(value: &Value) -> Result<(), &'static str> {
    if !value.is_object() {
        return Err("MCP server definition must be a JSON object");
    }
    if let Some(kind) = remote_kind(value)? {
        headers::command(value)?;
        if value.get("oauth").is_some() {
            if !matches!(kind, RemoteKind::Http(_)) {
                return Err("MCP OAuth requires HTTP or SSE transport");
            }
            oauth::Options::parse(value)?;
        }
        let url = value["url"].as_str().ok_or("MCP server requires a URL")?;
        if !url.trim().is_empty() && !url.contains("${") {
            kind.endpoint(url)?;
        }
        for (name, value) in remote_headers(value)? {
            kind.header_name(name)?;
            reqwest::header::HeaderValue::from_str(value)
                .map_err(|_| "Invalid MCP HTTP header value")?;
        }
    } else {
        if value.get("oauth").is_some() {
            return Err("MCP OAuth requires HTTP or SSE transport");
        }
        if value.get("headersHelper").is_some() {
            return Err("MCP headersHelper requires a remote transport");
        }
        stdio_config(value)?;
    }
    Ok(())
}

pub(super) struct ConnectorContext<'a> {
    pub(super) cwd: &'a Path,
    pub(super) config_home: Option<&'a Path>,
    pub(super) trust_file: Option<&'a Path>,
    pub(super) warn_untrusted: bool,
    pub(super) allowlist_stdio_env: bool,
    pub(super) channel: Option<mcp::ChannelListener>,
    pub(super) session_id: Option<String>,
}

pub(super) fn connector(
    name: &str,
    definition: &Definition,
    context: ConnectorContext<'_>,
) -> Result<Box<dyn mcp::Connector>, String> {
    let ConnectorContext {
        cwd,
        config_home,
        trust_file,
        warn_untrusted,
        allowlist_stdio_env,
        channel,
        session_id,
    } = context;
    let value = &definition.value;
    if let Some(kind) = remote_kind(value)? {
        let raw_url = value["url"].as_str().ok_or("MCP server requires a URL")?;
        let expanded = definition.expand(raw_url, true)?;
        if expanded.is_empty() {
            return Err("MCP server URL expanded to an empty string. Set the referenced environment variable or update the server's config and reconnect.".into());
        }
        let url = kind.endpoint(&expanded)?;
        let helper = headers::Helper::configured(
            definition,
            kind,
            name,
            raw_url,
            cwd,
            headers::Scope {
                config_home,
                trust_file,
                warn_untrusted,
            },
        )?;
        let headers = expanded_headers(definition)?;
        return match kind {
            RemoteKind::Http(kind) => Ok(Box::new(
                http::Remote::new(kind, url.as_str(), headers, value["timeout"].as_u64())?
                    .with_helper(helper)
                    .with_oauth(oauth::Entry::configured(
                        config_home,
                        name,
                        definition,
                        &url,
                    )),
            )),
            RemoteKind::WebSocket => Ok(Box::new(
                websocket::Remote::new(url, headers)?.with_helper(helper),
            )),
        };
    }
    if value.get("headersHelper").is_some() {
        return Err("MCP headersHelper requires a remote transport".into());
    }
    let mut config = stdio_config(value)?;
    config.allowlist_env = allowlist_stdio_env;
    config.command = definition.expand(&config.command, false)?;
    for value in config.args.iter_mut().chain(config.env.values_mut()) {
        *value = definition.expand(value, false)?;
    }
    if definition.isolates_provider_environment() {
        for &key in crate::plugins::eval::MODEL_AUTH_ENV {
            if std::env::var_os(key).is_some() {
                config.env.entry(key.to_owned()).or_default();
            }
        }
    }
    if let Some(plugin) = &definition.plugin {
        config.env.insert(
            "CLAUDE_PLUGIN_ROOT".into(),
            plugin.root.to_string_lossy().into_owned(),
        );
        config.env.insert(
            "CLAUDE_PROJECT_DIR".into(),
            plugin.project.to_string_lossy().into_owned(),
        );
    }
    if config.command.trim().is_empty() {
        return Err("MCP command is empty".into());
    }
    Ok(Box::new(config.in_directory_with_session(
        cwd.to_owned(),
        channel,
        session_id,
    )))
}
