use std::time::Duration;

use reqwest::header::{ACCEPT, HeaderMap};
use reqwest::{Client, Method, Response, StatusCode, Url};
use serde_json::Value;

use super::MAX_BODY;
use super::discovery::is_loopback;

pub(super) struct Network<'a> {
    client: Client,
    resource: &'a Url,
    pub(super) headers: HeaderMap,
}

impl<'a> Network<'a> {
    pub(super) fn new(resource: &'a Url, headers: &HeaderMap) -> Result<Self, String> {
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(12));
        if is_loopback(resource) {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|_| "Cannot initialize MCP OAuth client")?;
        Ok(Self {
            client,
            resource,
            headers: headers.clone(),
        })
    }

    pub(super) fn validate_endpoint(&self, url: &Url) -> Result<(), &'static str> {
        if !is_loopback(self.resource) && is_loopback(url) {
            return Err("Remote MCP OAuth servers cannot delegate sign-in to a localhost endpoint");
        }
        Ok(())
    }

    pub(super) fn request(
        &self,
        method: Method,
        target: Url,
    ) -> Result<reqwest::RequestBuilder, String> {
        self.validate_endpoint(&target)?;
        let same_origin = target.origin() == self.resource.origin();
        let request = self.client.request(method, target);
        Ok(if same_origin {
            request.headers(self.headers.clone())
        } else {
            request
        })
    }
}

pub(super) async fn fetch_document(
    network: &Network<'_>,
    url: Url,
) -> Result<Option<Value>, String> {
    let response = network
        .request(Method::GET, url)?
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| "MCP OAuth metadata request failed")?;
    if matches!(
        response.status(),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ) {
        return Ok(None);
    }
    document(response).await.map(Some)
}

pub(super) async fn document(mut response: Response) -> Result<Value, String> {
    if !response.status().is_success() {
        return Err(format!(
            "MCP OAuth request returned HTTP {}",
            response.status()
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "MCP OAuth response read failed")?
    {
        if bytes.len() + chunk.len() > MAX_BODY {
            return Err("MCP OAuth response is too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| "Invalid MCP OAuth JSON response".into())
}
