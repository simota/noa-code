use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Request, StatusCode, Url};
use serde_json::{Map, Value, json};

use super::remote::HookReply;
use super::runtime::HookRuntime;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct HttpHookPolicy {
    regular: HttpHookLimits,
    managed: HttpHookLimits,
    parent_blocks_unlisted_urls: bool,
    parent_blocks_unlisted_env: bool,
}

#[derive(Default)]
struct HttpHookLimits {
    urls: Option<BTreeSet<String>>,
    env: Option<BTreeSet<String>>,
}

impl HttpHookPolicy {
    pub(super) fn set_parent(&mut self, parent: Option<&Map<String, Value>>) {
        let empty_list = |key| {
            parent
                .and_then(|layer| layer.get(key))
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
        };
        self.parent_blocks_unlisted_urls = empty_list("allowedHttpHookUrls");
        self.parent_blocks_unlisted_env = empty_list("httpHookAllowedEnvVars");
    }

    pub(super) fn add(&mut self, settings: &Map<String, Value>, managed: bool) {
        let limits = if managed {
            &mut self.managed
        } else {
            &mut self.regular
        };
        for (key, entries) in [
            ("allowedHttpHookUrls", &mut limits.urls),
            ("httpHookAllowedEnvVars", &mut limits.env),
        ] {
            if let Some(values) = settings.get(key).and_then(Value::as_array) {
                entries
                    .get_or_insert_with(BTreeSet::new)
                    .extend(values.iter().filter_map(Value::as_str).map(str::to_owned));
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct HttpHook {
    pub(super) definition: HttpHookDefinition,
    policy: HookRuntime,
    pub(super) managed: bool,
    pub(super) timeout: Option<Duration>,
    pub(super) block_on_failure: bool,
}

#[derive(Clone, PartialEq)]
pub(super) struct HttpHookDefinition {
    pub(super) url: Url,
    headers: BTreeMap<String, String>,
    allowed_env: BTreeSet<String>,
    pub(super) condition: Option<String>,
    pub(super) plugin: Option<PathBuf>,
}

impl PartialEq for HttpHook {
    fn eq(&self, other: &Self) -> bool {
        self.definition == other.definition
            && self.managed == other.managed
            && self.timeout == other.timeout
            && self.block_on_failure == other.block_on_failure
    }
}

impl HttpHook {
    pub(super) fn parse(value: &Value, policy: HookRuntime, managed: bool) -> Option<Self> {
        let url = Url::parse(value["url"].as_str()?).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || value
                .get("if")
                .is_some_and(|condition| !condition.is_string())
        {
            return None;
        }
        let mut headers = BTreeMap::new();
        if let Some(configured) = value.get("headers") {
            for (name, value) in configured.as_object()? {
                headers.insert(name.clone(), value.as_str()?.to_owned());
            }
        }
        let allowed_env = value["allowedEnvVars"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        Some(Self {
            definition: HttpHookDefinition {
                url,
                headers,
                allowed_env,
                condition: value["if"].as_str().map(str::to_owned),
                plugin: None,
            },
            policy,
            managed,
            timeout: value["timeout"]
                .as_u64()
                .filter(|&seconds| seconds > 0)
                .map(Duration::from_secs),
            block_on_failure: value["onFailure"] == "block",
        })
    }

    pub(super) fn allowed(&self) -> bool {
        let policy = self.policy.http.read().expect("HTTP hook policy");
        let permits = |limits: &HttpHookLimits| {
            limits.urls.as_ref().is_none_or(|urls| {
                urls.iter()
                    .any(|pattern| url_matches(pattern, &self.definition.url))
            })
        };
        permits(&policy.managed)
            && (self.managed || permits(&policy.regular))
            && (!policy.parent_blocks_unlisted_urls
                || policy.managed.urls.is_some()
                || !self.managed && policy.regular.urls.is_some())
    }

    fn request(
        &self,
        client: &Client,
        input: &[u8],
        timeout: Duration,
        environment: impl Fn(&str) -> Option<String>,
    ) -> io::Result<Request> {
        let policy = self.policy.http.read().expect("HTTP hook policy");
        let mut headers = HeaderMap::new();
        for (name, template) in &self.definition.headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| io::Error::other("invalid HTTP hook header name"))?;
            if matches!(
                name.as_str(),
                "host"
                    | "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "proxy-authorization"
            ) {
                return Err(io::Error::other(
                    "HTTP hook cannot replace a transport header",
                ));
            }
            let expanded = expand_header(template, |name| {
                let permits = |limits: &HttpHookLimits| {
                    limits.env.as_ref().is_none_or(|vars| vars.contains(name))
                };
                (self.definition.allowed_env.contains(name)
                    && !self.policy.environment_exclusions().contains(&name)
                    && !matches!(
                        name,
                        "ANTHROPIC_API_KEY"
                            | "CLAUDE_CODE_SESSION_ACCESS_TOKEN"
                            | "AWS_BEARER_TOKEN_BEDROCK"
                            | "ANTHROPIC_AWS_API_KEY"
                            | "ANTHROPIC_IDENTITY_TOKEN"
                            | "ANTHROPIC_IDENTITY_TOKEN_FILE"
                            | "OPENAI_API_KEY"
                            | "TYPESAFE_API_KEY"
                    )
                    && permits(&policy.managed)
                    && (self.managed || permits(&policy.regular))
                    && (!policy.parent_blocks_unlisted_env
                        || policy.managed.env.is_some()
                        || !self.managed && policy.regular.env.is_some()))
                .then(|| environment(name))
                .flatten()
            });
            let mut value = HeaderValue::from_str(&expanded)
                .map_err(|_| io::Error::other("invalid HTTP hook header value"))?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        client
            .post(self.definition.url.clone())
            .headers(headers)
            .body(input.to_vec())
            .timeout(self.timeout.unwrap_or(timeout))
            .build()
            .map_err(http_error)
    }

    pub(super) async fn call(
        &self,
        input: &[u8],
        timeout: Duration,
        valid: impl FnOnce(&Value) -> bool,
    ) -> io::Result<HookReply> {
        if !self.allowed() {
            return Ok(HookReply::Skipped);
        }
        static CLIENT: OnceLock<Result<Client, reqwest::Error>> = OnceLock::new();
        let client = CLIENT
            .get_or_init(|| {
                Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
            })
            .as_ref()
            .map_err(|_| io::Error::other("cannot initialize HTTP hook client"))?;
        let request = self.request(client, input, timeout, |name| std::env::var(name).ok())?;
        let mut response = client.execute(request).await.map_err(http_error)?;
        let status = response.status();
        if !status.is_success() {
            return Err(response_status_error(status));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(http_error)? {
            if body.len() + chunk.len() > 2 * 1024 * 1024 {
                return Err(io::Error::other("HTTP hook response is too large"));
            }
            body.extend_from_slice(&chunk);
        }
        decode_body(&body, valid).map(HookReply::Json)
    }
}

fn http_error(error: reqwest::Error) -> io::Error {
    if error.is_timeout() {
        io::Error::new(io::ErrorKind::TimedOut, "HTTP hook request timed out")
    } else {
        io::Error::other("HTTP hook request failed")
    }
}

fn response_status_error(status: StatusCode) -> io::Error {
    io::Error::other(format!("HTTP hook returned status {}", status.as_u16()))
}

fn decode_body(body: &[u8], valid: impl FnOnce(&Value) -> bool) -> io::Result<Value> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    let mut value = serde_json::from_slice::<Value>(body)
        .ok()
        .filter(Value::is_object)
        .filter(valid)
        .ok_or_else(|| io::Error::other("invalid HTTP hook response"))?;
    let fields = value.as_object_mut().expect("HTTP hook response object");
    fields.remove("async");
    Ok(value)
}

fn url_matches(pattern: &str, url: &Url) -> bool {
    let authority = |value: &str| {
        value.split_once("://").map(|(scheme, target)| {
            let end = target.find(['/', '?']).unwrap_or(target.len());
            let (host_port, tail) = target.split_at(end);
            let host_end = if host_port.starts_with('[') {
                host_port.find(']').map_or(host_port.len(), |end| end + 1)
            } else {
                host_port.find(':').unwrap_or(host_port.len())
            };
            let (host, port) = host_port.split_at(host_end);
            format!(
                "{}://{}{}{}",
                scheme.to_ascii_lowercase(),
                host.trim_end_matches('.').to_ascii_lowercase(),
                port,
                tail
            )
        })
    };
    let Some(target) = authority(url.as_str()) else {
        return false;
    };
    if !pattern.contains('*') {
        return Url::parse(pattern)
            .ok()
            .and_then(|url| authority(url.as_str()))
            .as_deref()
            == Some(&target);
    }
    let pattern = authority(pattern).unwrap_or_else(|| pattern.to_owned());
    let mut parts = pattern.split('*');
    let prefix = parts.next().expect("pattern prefix");
    let suffix = parts.next_back().expect("pattern suffix");
    let Some(mut middle) = target
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(suffix))
    else {
        return false;
    };
    for part in parts {
        let Some((_, rest)) = middle.split_once(part) else {
            return false;
        };
        middle = rest;
    }
    true
}

fn expand_header(template: &str, environment: impl Fn(&str) -> Option<String>) -> String {
    let mut result = String::new();
    let mut remaining = template;
    while let Some((before, after)) = remaining.split_once('$') {
        result.push_str(before);
        let identifier = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
        let name = if let Some(braced) = after.strip_prefix('{') {
            braced
                .split_once('}')
                .filter(|(name, _)| !name.is_empty() && name.chars().all(identifier))
        } else {
            let end = after.find(|ch| !identifier(ch)).unwrap_or(after.len());
            (end > 0).then(|| after.split_at(end))
        };
        if let Some((name, rest)) = name {
            if let Some(value) = environment(name) {
                result.push_str(&value);
            }
            remaining = rest;
        } else {
            result.push('$');
            remaining = after;
        }
    }
    result.push_str(remaining);
    result
}
