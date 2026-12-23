use noa_code_anthropic::gateway_headers_authenticate;

use super::environment::{FOUNDRY, FOUNDRY_API_KEY, FOUNDRY_AUTH_TOKEN, FOUNDRY_RESOURCE};
use super::{CloudAuthentication, CloudProvider, inherited_credential, non_empty};
use crate::settings::GatewaySettings;

pub(super) fn foundry_destination(
    config: &GatewaySettings,
) -> Result<(String, Option<String>), String> {
    if let Some(base) = non_empty(config, FOUNDRY[1]) {
        return Ok((base, None));
    }
    let resource = non_empty(config, FOUNDRY_RESOURCE).ok_or_else(|| {
        format!(
            "Set {FOUNDRY_RESOURCE} or {} for Microsoft Foundry",
            FOUNDRY[1]
        )
    })?;
    if resource.len() > 63
        || !resource.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !resource.ends_with(|c: char| c.is_ascii_alphanumeric())
        || !resource
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(format!("Set {FOUNDRY_RESOURCE} to a resource name"));
    }
    Ok((
        format!("https://{resource}.services.ai.azure.com/anthropic"),
        Some(resource),
    ))
}

pub(super) fn foundry_authentication(
    config: &GatewaySettings,
    base: &str,
    delegate_auth: bool,
) -> Result<CloudAuthentication, String> {
    let inherit_auth = matches_foundry_launch(base);
    let credential = |key| inherited_credential(config, key, inherit_auth);
    if let Some(token) = credential(FOUNDRY_AUTH_TOKEN) {
        gateway_headers_authenticate("", &token)
            .map_err(|_| format!("Invalid {FOUNDRY_AUTH_TOKEN} header value"))?;
        Ok(CloudAuthentication::Bearer(token))
    } else if let Some(key) = credential(FOUNDRY_API_KEY) {
        let key = crate::providers::parse_anthropic_api_key(&key)
            .map_err(|_| format!("Invalid {FOUNDRY_API_KEY} header value"))?
            .expect("nonempty Foundry key");
        Ok(CloudAuthentication::ApiKey(key))
    } else if delegate_auth {
        Ok(CloudAuthentication::Gateway)
    } else {
        Ok(CloudAuthentication::FoundryEntra)
    }
}

pub(super) fn matches_foundry_launch(base: &str) -> bool {
    CloudProvider::Foundry
        .destination(&GatewaySettings::default())
        .as_deref()
        .is_none_or(|launch| launch.trim_end_matches('/') == base.trim_end_matches('/'))
}

pub(super) fn is_native_foundry_endpoint(endpoint: &str) -> bool {
    reqwest::Url::parse(endpoint).is_ok_and(|url| {
        url.scheme() == "https"
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path().trim_end_matches('/') == "/anthropic"
            && url.host_str().is_some_and(|host| {
                host.strip_suffix(".services.ai.azure.com")
                    .is_some_and(|label| !label.is_empty() && !label.contains('.'))
            })
    })
}
