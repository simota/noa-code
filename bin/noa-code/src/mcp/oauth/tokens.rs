use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::{Method, Url};
use serde_json::{Value, json};

use super::CHANGED_AUTHORITY;
use super::client::{ClientMethod, client_form, token_request};
use super::discovery::{endpoint, issuer_metadata, required_url};
use super::network::{Network, fetch_document};
use super::store::RegisteredClient;

pub(super) async fn revoke(
    resource: &Url,
    saved: &Value,
    registered: Option<&RegisteredClient>,
    metadata_override: Option<&str>,
    resolve_headers: impl Future<Output = Result<HeaderMap, String>>,
) -> Result<(), String> {
    let Some(issuer) = saved["issuer"].as_str() else {
        return Ok(());
    };
    let issuer = endpoint(issuer)?;
    let token_endpoint = required_url(saved, "token_endpoint")?;
    if registered.is_some_and(|client| !client.matches_authority(&issuer, &token_endpoint)) {
        return Err("MCP OAuth authorization server changed".into());
    }
    let metadata_url = metadata_override.map(endpoint).transpose()?;
    if metadata_url
        .as_ref()
        .is_some_and(|url| url.scheme() != "https")
    {
        return Err("MCP OAuth metadata override must use HTTPS".into());
    }
    let mut network = Network::new(resource, &HeaderMap::new())?;
    let mut pending_headers = Some(resolve_headers);
    let discovery_url = metadata_url.as_ref().unwrap_or(&issuer);
    network.validate_endpoint(discovery_url)?;
    if discovery_url.origin() == resource.origin() {
        network.headers = pending_headers
            .take()
            .expect("unresolved MCP gateway headers")
            .await?;
    }
    let metadata = if let Some(url) = metadata_url {
        fetch_document(&network, url)
            .await?
            .ok_or("MCP OAuth metadata override did not return a document")?
    } else {
        issuer_metadata(&network, &issuer).await?
    };
    if required_url(&metadata, "issuer")? != issuer
        || required_url(&metadata, "token_endpoint")? != token_endpoint
    {
        return Err("MCP OAuth authorization server changed".into());
    }
    if metadata.get("revocation_endpoint").is_none() {
        return Ok(());
    }
    let revocation = required_url(&metadata, "revocation_endpoint")?;
    let client_id = saved["client_id"]
        .as_str()
        .ok_or("MCP OAuth client ID is missing")?;
    let authentication = registered
        .map(|client| {
            let method =
                ClientMethod::advertised(&metadata["revocation_endpoint_auth_methods_supported"])?;
            Ok::<_, &str>((method, client.password.as_str()))
        })
        .transpose()?;
    if revocation.origin() == resource.origin()
        && let Some(resolve_headers) = pending_headers
    {
        network.headers = resolve_headers.await?;
    }
    let mut result = Ok(());
    for kind in ["refresh_token", "access_token"] {
        if let Some(token) = saved[kind].as_str() {
            let outcome = revoke_token(
                &network,
                &revocation,
                client_id,
                authentication,
                kind,
                token,
            )
            .await;
            result = result.and(outcome);
        }
    }
    result
}

async fn revoke_token(
    network: &Network<'_>,
    endpoint: &Url,
    client_id: &str,
    authentication: Option<(ClientMethod, &str)>,
    kind: &str,
    token: &str,
) -> Result<(), String> {
    let request = network.request(Method::POST, endpoint.clone())?;
    let fields = [("token", token), ("token_type_hint", kind)];
    let (request, form) = client_form(request, client_id, authentication, &fields)?;
    let response = request
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await
        .map_err(|_| "MCP OAuth revocation request failed")?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!(
            "MCP OAuth revocation returned HTTP {}",
            response.status()
        ))
    }
}

pub(super) async fn refresh(
    resource: &Url,
    headers: &HeaderMap,
    saved: &Value,
    registered: Option<&RegisteredClient>,
) -> Result<Value, String> {
    let refresh_token = saved["refresh_token"]
        .as_str()
        .ok_or("Sign in again to this MCP server")?;
    let client_id = saved["client_id"]
        .as_str()
        .ok_or("MCP OAuth client ID is missing")?;
    let endpoint = required_url(saved, "token_endpoint")?;
    let authentication = if let Some(registered) = registered {
        let issuer = required_url(saved, "issuer")?;
        if !registered.matches_authority(&issuer, &endpoint) {
            return Err(CHANGED_AUTHORITY.into());
        }
        Some((
            ClientMethod::stored(&saved["client_authentication"])?,
            registered.password.as_str(),
        ))
    } else {
        None
    };
    let result = token_request(
        &Network::new(resource, headers)?,
        &endpoint,
        client_id,
        authentication,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("resource", resource.as_str()),
        ],
    )
    .await?;
    let mut updated = update_tokens(result, Some(refresh_token))?;
    updated["client_id"] = json!(client_id);
    updated["token_endpoint"] = json!(endpoint.as_str());
    updated["login_id"] = saved["login_id"].clone();
    updated["issuer"] = saved["issuer"].clone();
    if registered.is_some() {
        updated["client_authentication"] = saved["client_authentication"].clone();
    }
    Ok(updated)
}

pub(super) fn update_tokens(result: Value, prior_refresh: Option<&str>) -> Result<Value, String> {
    let access = result["access_token"]
        .as_str()
        .ok_or("MCP OAuth did not issue an access token")?;
    bearer(access)?;
    if !result["token_type"]
        .as_str()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("Bearer"))
    {
        return Err("MCP OAuth did not issue a Bearer token".into());
    }
    let refresh = result["refresh_token"]
        .as_str()
        .filter(|value| !value.is_empty())
        .or(prior_refresh);
    let expiry = result["expires_in"]
        .as_u64()
        .map(|seconds| now().saturating_add(seconds));
    Ok(json!({"access_token":access,"refresh_token":refresh,"expires_at":expiry}))
}

pub(super) fn bearer(token: &str) -> Result<HeaderValue, &'static str> {
    if token.is_empty() || !token.is_ascii() || token.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err("Invalid MCP OAuth Bearer token");
    }
    let mut header = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| "Invalid MCP OAuth Bearer token")?;
    header.set_sensitive(true);
    Ok(header)
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
