use reqwest::Url;
use serde_json::Value;

use crate::mcp::http;

use super::Options;
use super::challenge::Challenge;
use super::network::{Network, fetch_document};

pub(super) struct Discovery {
    pub(super) issuer: Url,
    pub(super) authorization: Url,
    pub(super) token: Url,
    pub(super) registration: Option<Url>,
    pub(super) scopes: Option<String>,
    pub(super) client_methods: Value,
}

pub(super) async fn discover(
    network: &Network<'_>,
    resource: &Url,
    challenge: Challenge,
    options: &Options,
) -> Result<Discovery, String> {
    let mut resource_scopes = None;
    let (issuer, metadata) = if let Some(override_url) = &options.metadata {
        let document = fetch_document(network, override_url.clone())
            .await?
            .ok_or("MCP OAuth metadata override did not return a document")?;
        (required_url(&document, "issuer")?, document)
    } else {
        let locations = if let Some(location) = &challenge.metadata {
            vec![endpoint(location)?]
        } else {
            let by_path = well_known(resource, "oauth-protected-resource", false);
            let root = well_known(resource, "oauth-protected-resource", true);
            if by_path == root {
                vec![root]
            } else {
                vec![by_path, root]
            }
        };
        let mut advertised = None;
        for location in locations {
            if let Some(document) = fetch_document(network, location).await? {
                let reported = required_url(&document, "resource")?;
                if &reported != resource {
                    return Err(
                        "OAuth protected resource metadata names a different MCP server".into(),
                    );
                }
                resource_scopes = scopes(&document);
                let server = document["authorization_servers"]
                    .as_array()
                    .and_then(|servers| servers.first())
                    .and_then(Value::as_str)
                    .ok_or("OAuth protected resource metadata has no authorization server")?;
                advertised = Some(endpoint(server)?);
                break;
            }
        }
        if challenge.metadata.is_some() && advertised.is_none() {
            return Err("MCP server's OAuth resource metadata is unavailable".into());
        }
        let issuer = advertised.unwrap_or_else(|| origin(resource));
        let metadata = issuer_metadata(network, &issuer).await?;
        (issuer, metadata)
    };
    if !metadata["code_challenge_methods_supported"]
        .as_array()
        .is_some_and(|methods| methods.iter().any(|method| method == "S256"))
    {
        return Err("MCP OAuth authorization server does not advertise PKCE S256".into());
    }
    let fields = options
        .scopes
        .clone()
        .or_else(|| {
            if options.metadata.is_some() {
                scopes(&metadata)
            } else {
                None
            }
        })
        .or(challenge.scope)
        .or(resource_scopes);
    let fields = fields.map(|value| {
        let mut scopes: Vec<_> = value.split_ascii_whitespace().collect();
        if !scopes.contains(&"offline_access")
            && metadata["scopes_supported"]
                .as_array()
                .is_some_and(|supported| supported.iter().any(|scope| scope == "offline_access"))
        {
            scopes.push("offline_access");
        }
        scopes.join(" ")
    });
    let discovery = Discovery {
        issuer,
        authorization: required_url(&metadata, "authorization_endpoint")?,
        token: required_url(&metadata, "token_endpoint")?,
        registration: metadata
            .get("registration_endpoint")
            .map(|_| required_url(&metadata, "registration_endpoint"))
            .transpose()?,
        scopes: fields,
        client_methods: metadata["token_endpoint_auth_methods_supported"].clone(),
    };
    network.validate_endpoint(&discovery.issuer)?;
    network.validate_endpoint(&discovery.authorization)?;
    network.validate_endpoint(&discovery.token)?;
    if let Some(registration) = &discovery.registration {
        network.validate_endpoint(registration)?;
    }
    Ok(discovery)
}

pub(super) async fn issuer_metadata(network: &Network<'_>, issuer: &Url) -> Result<Value, String> {
    if issuer.query().is_some() {
        return Err("OAuth issuer must not contain a query".into());
    }
    let oauth = well_known(issuer, "oauth-authorization-server", false);
    let oidc = well_known(issuer, "openid-configuration", false);
    let mut locations = vec![oauth, oidc.clone()];
    let mut oidc_suffix = issuer.clone();
    oidc_suffix.set_path(&format!(
        "{}/.well-known/openid-configuration",
        issuer.path().trim_end_matches('/')
    ));
    if oidc_suffix != oidc {
        locations.push(oidc_suffix);
    }
    for location in locations {
        if let Some(document) = fetch_document(network, location).await? {
            if required_url(&document, "issuer")? != *issuer {
                return Err("OAuth authorization server metadata has an unexpected issuer".into());
            }
            return Ok(document);
        }
    }
    Err("MCP OAuth authorization server metadata was not found".into())
}

fn scopes(document: &Value) -> Option<String> {
    let values = document["scopes_supported"].as_array()?;
    (!values.is_empty()).then(|| {
        values
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ")
    })
}

fn origin(url: &Url) -> Url {
    let mut url = url.clone();
    url.set_path("/");
    url.set_query(None);
    url
}

fn well_known(url: &Url, name: &str, root: bool) -> Url {
    let mut location = origin(url);
    let tail = if root {
        ""
    } else {
        url.path().trim_end_matches('/')
    };
    location.set_path(&format!("/.well-known/{name}{tail}"));
    location
}

pub(super) fn endpoint(value: &str) -> Result<Url, &'static str> {
    let url = http::endpoint(value)?;
    if url.scheme() != "https" && !is_loopback(&url) {
        return Err("MCP OAuth URLs require HTTPS outside loopback");
    }
    Ok(url)
}

pub(super) fn is_loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.trim_end_matches('.') == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

pub(super) fn required_url(value: &Value, key: &str) -> Result<Url, String> {
    endpoint(
        value[key]
            .as_str()
            .ok_or_else(|| format!("MCP OAuth metadata is missing {key}"))?,
    )
    .map_err(str::to_owned)
}
