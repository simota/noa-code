use std::path::Path;

use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap};
use reqwest::{Method, Response, StatusCode, Url};
use serde_json::{Value, json};

use super::{Definition, RemoteKind, headers, http, remote_kind};

mod browser;
mod challenge;
mod client;
mod discovery;
mod network;
mod pkce;
mod store;
mod tokens;

pub(crate) use browser::read_hidden;
pub(super) use challenge::{Challenge, insufficient_scope};
pub(super) use store::{Entry, RegistrationRemoval};

use challenge::{challenge, scope_list};
use client::{ClientMethod, register, token_request};
use discovery::{Discovery, discover, endpoint};
use network::Network;
use pkce::{challenge_for, random};
use store::PendingScope;
use tokens::{bearer, now, refresh, revoke, update_tokens};

const MAX_BODY: usize = 256 * 1024;
const MAX_CHALLENGE_VALUE: usize = 4096;
pub(super) const CLIENT_SECRET_ID: &str = "clientSecretId";
const CHANGED_AUTHORITY: &str = "The MCP OAuth authorization server changed. Register the client secret again before signing in.";

pub(super) struct Target {
    pub(super) entry: Entry,
    pub(super) url: Url,
    kind: http::Kind,
}

impl Target {
    pub(super) fn configured(
        profile: Option<&Path>,
        name: &str,
        definition: &Definition,
    ) -> Result<Self, String> {
        let value = &definition.value;
        let Some(transport @ RemoteKind::Http(kind)) = remote_kind(value)? else {
            return Err("MCP OAuth sign-in requires an HTTP or SSE MCP server".into());
        };
        if definition.url_placeholder() {
            return Err(super::NO_MCP_URL.into());
        }
        let raw_url = value["url"].as_str().ok_or("MCP server requires a URL")?;
        let url = transport.endpoint(&definition.expand(raw_url, true)?)?;
        let entry = Entry::configured(profile, name, definition, &url).ok_or(
            "MCP OAuth sign-in requires a saved server definition and a configuration directory",
        )?;
        Ok(Self { entry, url, kind })
    }

    fn remote(
        &self,
        name: &str,
        definition: &Definition,
        cwd: &Path,
        scope: Option<headers::Scope<'_>>,
    ) -> Result<http::Remote, String> {
        let value = &definition.value;
        let helper = scope
            .map(|scope| {
                headers::Helper::configured(
                    definition,
                    RemoteKind::Http(self.kind),
                    name,
                    value["url"].as_str().expect("OAuth target URL"),
                    cwd,
                    scope,
                )
            })
            .transpose()?
            .flatten();
        let headers = super::expanded_headers(definition)?;
        Ok(http::Remote::new(
            self.kind,
            self.url.as_str(),
            headers,
            value["timeout"].as_u64(),
        )?
        .with_helper(helper))
    }

    pub(super) async fn sign_in(
        &self,
        name: &str,
        definition: &Definition,
        cwd: &Path,
        scope: headers::Scope<'_>,
        no_browser: bool,
    ) -> Result<bool, String> {
        self.remote(name, definition, cwd, Some(scope))?
            .sign_in(&self.entry, Options::parse(&definition.value)?, no_browser)
            .await
    }

    pub(super) async fn sign_out(
        &self,
        name: &str,
        definition: &Definition,
        cwd: &Path,
        helper_scope: Option<headers::Scope<'_>>,
    ) -> Result<bool, String> {
        self.entry
            .clear(
                definition.value["oauth"]["authServerMetadataUrl"].as_str(),
                async {
                    let mut headers = self
                        .remote(name, definition, cwd, helper_scope)?
                        .oauth_headers()
                        .await?;
                    headers.remove(AUTHORIZATION);
                    Ok(headers)
                },
            )
            .await
    }
}

#[derive(Default)]
pub(super) struct Options {
    pub(super) client_id: Option<String>,
    pub(super) port: Option<u16>,
    scopes: Option<String>,
    metadata: Option<Url>,
}

impl Options {
    pub(super) fn parse(definition: &Value) -> Result<Self, &'static str> {
        let Some(value) = definition.get("oauth") else {
            return Ok(Self::default());
        };
        if !value.is_object() {
            return Err("MCP oauth configuration must be an object");
        }
        if value.get("clientSecret").is_some() {
            return Err("Use --client-secret to store the MCP OAuth client secret privately");
        }
        let text = |key: &str| {
            value
                .get(key)
                .map(|value| {
                    value
                        .as_str()
                        .filter(|value| !value.trim().is_empty())
                        .map(str::to_owned)
                        .ok_or("Invalid string in MCP oauth configuration")
                })
                .transpose()
        };
        let client_id = text("clientId")?;
        if let Some(marker) = text(CLIENT_SECRET_ID)?
            && (client_id.is_none()
                || crate::managed_sessions::parse_session_id(&marker)
                    .as_ref()
                    .ok()
                    != Some(&marker))
        {
            return Err("Invalid private MCP OAuth client registration");
        }
        Ok(Self {
            client_id,
            port: value
                .get("callbackPort")
                .map(|port| {
                    port.as_u64()
                        .and_then(|port| u16::try_from(port).ok())
                        .filter(|&port| port != 0)
                        .ok_or("MCP OAuth callback port must be between 1 and 65535")
                })
                .transpose()?,
            scopes: text("scopes")?,
            metadata: text("authServerMetadataUrl")?
                .map(|source| {
                    endpoint(&source).and_then(|url| {
                        (url.scheme() == "https")
                            .then_some(url)
                            .ok_or("MCP OAuth metadata override must use HTTPS")
                    })
                })
                .transpose()?,
        })
    }
}

pub(super) fn env_callback_port() -> Result<Option<u16>, &'static str> {
    let raw = match std::env::var("MCP_OAUTH_CALLBACK_PORT") {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => return Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err("MCP_OAUTH_CALLBACK_PORT must be between 1 and 65535");
        }
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let port = trimmed
        .parse::<u16>()
        .ok()
        .filter(|&port| port != 0)
        .ok_or("MCP_OAUTH_CALLBACK_PORT must be between 1 and 65535")?;
    Ok(Some(port))
}

pub(super) fn client_password() -> Result<String, String> {
    let password = match std::env::var("MCP_CLIENT_SECRET") {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => browser::prompt_client_password()?,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err("MCP OAuth client secret must be UTF-8".into());
        }
    };
    if password.is_empty() {
        return Err("MCP OAuth client secret is empty".into());
    }
    Ok(password)
}

pub(super) async fn login(
    store: &Entry,
    resource: &Url,
    kind: http::Kind,
    headers: HeaderMap,
    options: Options,
    no_browser: bool,
) -> Result<bool, String> {
    if headers.contains_key(AUTHORIZATION) {
        return Err("This MCP server is configured with an Authorization header.".into());
    }
    let registered = store.registered_client()?;
    let pending = store.pending_scope()?;
    endpoint(resource.as_str())?;
    let network = Network::new(resource, &headers)?;
    let response = probe_resource(&network, resource, kind).await?;
    let status = response.status();
    if status.is_success()
        && options.metadata.is_none()
        && registered.is_none()
        && pending.is_none()
    {
        return Ok(false);
    }
    if !status.is_success() && !matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(format!(
            "MCP server replied with HTTP {status} during sign-in"
        ));
    }
    let challenge = sign_in_challenge(&response, pending.as_ref());
    drop(response);
    let discovery = discover(&network, resource, challenge, &options).await?;
    if let Some(pending) = &pending
        && (pending
            .token
            .as_ref()
            .is_some_and(|token| token != &discovery.token)
            || pending
                .issuer
                .as_ref()
                .is_some_and(|issuer| issuer != &discovery.issuer))
    {
        return Err("The MCP OAuth authorization server changed. Clear the saved sign-in before signing in again.".into());
    }
    let method = if let Some(registered) = &registered {
        if !registered.matches_authority(&discovery.issuer, &discovery.token) {
            return Err(CHANGED_AUTHORITY.into());
        }
        Some(ClientMethod::advertised(&discovery.client_methods)?)
    } else {
        None
    };
    let port = match options.port {
        Some(port) => Some(port),
        None => env_callback_port()?,
    };
    let redirect = browser::Redirect::new(port, no_browser).await?;
    let redirect_url = redirect.uri().to_owned();
    let client_id = match options.client_id {
        Some(id) => id,
        None => register(&network, &discovery, &redirect_url).await?,
    };
    let verifier = random().map_err(|_| "Cannot generate MCP OAuth PKCE randomness")?;
    let state = random().map_err(|_| "Cannot generate MCP OAuth state")?;
    let code_challenge = challenge_for(&verifier).await?;
    let authorization_url = authorization_url(
        &discovery,
        &client_id,
        redirect_url.as_str(),
        resource,
        &state,
        &code_challenge,
    );
    let code = redirect
        .authorize(&authorization_url, &state, &discovery.issuer)
        .await?;
    let registered = if method.is_some() {
        Some(
            store
                .bind_client(&discovery.issuer, &discovery.token)
                .await?,
        )
    } else {
        None
    };
    let result = token_request(
        &network,
        &discovery.token,
        &client_id,
        method.zip(registered.as_ref().map(|client| client.password.as_str())),
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", redirect_url.as_str()),
            ("code_verifier", &verifier),
            ("resource", resource.as_str()),
        ],
    )
    .await?;
    let token = signed_in_token(result, client_id, &discovery, method)?;
    store.save(token).await?;
    Ok(true)
}

fn sign_in_challenge(response: &Response, pending: Option<&PendingScope>) -> Challenge {
    let status = response.status();
    let mut challenge = if status == StatusCode::FORBIDDEN {
        insufficient_scope(response.headers()).unwrap_or_else(|| challenge(response.headers()))
    } else {
        challenge(response.headers())
    };
    if let Some(pending) = pending {
        if let Some(scope) = &pending.challenge.scope {
            challenge.scope = Some(scope.clone());
        }
        if let Some(metadata) = &pending.challenge.metadata {
            challenge.metadata = Some(metadata.clone());
        }
    }
    challenge
}

fn signed_in_token(
    result: Value,
    client_id: String,
    discovery: &Discovery,
    method: Option<ClientMethod>,
) -> Result<Value, String> {
    let mut token = update_tokens(result, None)?;
    token["client_id"] = json!(client_id);
    token["token_endpoint"] = json!(discovery.token.as_str());
    token["issuer"] = json!(discovery.issuer.as_str());
    if let Some(method) = method {
        token["client_authentication"] = json!(method.name());
    }
    token["login_id"] = json!(
        crate::managed_sessions::random_session_id()
            .map_err(|_| "Cannot identify this MCP OAuth sign-in")?
    );
    Ok(token)
}

async fn probe_resource(
    network: &Network<'_>,
    resource: &Url,
    kind: http::Kind,
) -> Result<Response, String> {
    Ok(match kind {
        http::Kind::Http => network
            .request(Method::POST, resource.clone())?
            .header(ACCEPT, "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc":"2.0","id":1,"method":"initialize","params":{
                    "protocolVersion":"2025-11-25","capabilities":{},
                    "clientInfo":{"name":"noa-code","version":env!("CARGO_PKG_VERSION")}
                }
            })),
        http::Kind::Sse => network
            .request(Method::GET, resource.clone())?
            .header(ACCEPT, "text/event-stream"),
    }
    .send()
    .await
    .map_err(|_| "Cannot contact the MCP server")?)
}

fn authorization_url(
    discovery: &Discovery,
    client_id: &str,
    redirect_url: &str,
    resource: &Url,
    state: &str,
    code_challenge: &str,
) -> Url {
    let mut authorization_url = discovery.authorization.clone();
    authorization_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_url)
        .append_pair("resource", resource.as_str())
        .append_pair("state", state)
        .append_pair("code_challenge", code_challenge)
        .append_pair("code_challenge_method", "S256");
    if let Some(scopes) = &discovery.scopes {
        authorization_url
            .query_pairs_mut()
            .append_pair("scope", scopes);
    }
    authorization_url
}

#[cfg(test)]
mod tests;
