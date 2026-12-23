use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::{Method, Url};
use serde_json::{Value, json};

use super::discovery::Discovery;
use super::network::{Network, document};

#[derive(Clone, Copy)]
pub(super) enum ClientMethod {
    Basic,
    Post,
}

impl ClientMethod {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Basic => "client_secret_basic",
            Self::Post => "client_secret_post",
        }
    }

    pub(super) fn advertised(methods: &Value) -> Result<Self, &'static str> {
        let supports = |method: Self| {
            methods
                .as_array()
                .is_some_and(|methods| methods.iter().any(|advertised| advertised == method.name()))
        };
        if methods.is_null() || supports(Self::Basic) {
            Ok(Self::Basic)
        } else if supports(Self::Post) {
            Ok(Self::Post)
        } else {
            Err("MCP OAuth authorization server does not advertise client secret authentication")
        }
    }

    pub(super) fn stored(value: &Value) -> Result<Self, &'static str> {
        match value.as_str() {
            Some("client_secret_basic") => Ok(Self::Basic),
            Some("client_secret_post") => Ok(Self::Post),
            _ => Err("Invalid stored MCP OAuth client authentication method"),
        }
    }
}

pub(super) async fn register(
    network: &Network<'_>,
    discovery: &Discovery,
    redirect: &str,
) -> Result<String, String> {
    let endpoint = discovery
        .registration
        .as_ref()
        .ok_or("MCP OAuth requires a preconfigured client ID or dynamic client registration")?;
    let response = network
        .request(Method::POST, endpoint.clone())?
        .json(&json!({
            "client_name":"noa-code", "redirect_uris":[redirect],
            "grant_types":["authorization_code","refresh_token"],
            "response_types":["code"],"token_endpoint_auth_method":"none",
        }))
        .send()
        .await
        .map_err(|_| "MCP OAuth client registration failed")?;
    let data = document(response).await?;
    if data
        .get("token_endpoint_auth_method")
        .is_some_and(|method| method != "none")
    {
        return Err("MCP OAuth registration did not issue a public client".into());
    }
    data["client_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "MCP OAuth registration did not return a client ID".into())
}

pub(super) async fn token_request(
    network: &Network<'_>,
    endpoint: &Url,
    client_id: &str,
    authentication: Option<(ClientMethod, &str)>,
    fields: &[(&str, &str)],
) -> Result<Value, String> {
    let request = network.request(Method::POST, endpoint.clone())?;
    let (request, form) = client_form(request, client_id, authentication, fields)?;
    let response = request
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(ACCEPT, "application/json")
        .body(form)
        .send()
        .await
        .map_err(|_| "MCP OAuth token request failed")?;
    document(response).await
}

pub(super) fn client_form(
    mut request: reqwest::RequestBuilder,
    client_id: &str,
    authentication: Option<(ClientMethod, &str)>,
    fields: &[(&str, &str)],
) -> Result<(reqwest::RequestBuilder, String), &'static str> {
    let mut pairs = fields.to_vec();
    match authentication {
        Some((ClientMethod::Basic, password)) => {
            let pair = format!("{}:{}", form_value(client_id), form_value(password));
            let mut value = HeaderValue::from_str(&format!(
                "Basic {}",
                noa_code_core::encode_base64(pair.as_bytes())
            ))
            .map_err(|_| "Invalid MCP OAuth client authentication")?;
            value.set_sensitive(true);
            request = request.header(AUTHORIZATION, value);
        }
        Some((ClientMethod::Post, password)) => {
            pairs.extend([("client_id", client_id), ("client_secret", password)])
        }
        None => pairs.push(("client_id", client_id)),
    }
    Ok((request, form_body(&pairs)))
}

fn form_value(value: &str) -> String {
    let encoded = form_body(&[("", value)]);
    encoded[1..].to_owned()
}

fn form_body(fields: &[(&str, &str)]) -> String {
    let mut form = Url::parse("https://localhost/").expect("form serializer URL");
    form.query_pairs_mut().extend_pairs(fields.iter().copied());
    form.query().unwrap_or_default().to_owned()
}
