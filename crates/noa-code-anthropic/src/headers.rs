use std::cmp::Reverse;
use std::collections::HashMap;

use noa_code_core::ModelError;
use reqwest::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
    TRANSFER_ENCODING,
};

pub const CUSTOM_HEADERS_ENV: &str = "ANTHROPIC_CUSTOM_HEADERS";
pub const AUTH_TOKEN_ENV: &str = "ANTHROPIC_AUTH_TOKEN";

#[derive(Debug, Default)]
pub(super) struct CustomHeaders {
    pub(super) values: HeaderMap,
}

impl CustomHeaders {
    pub(super) fn parse(configured: &str, auth_token: &str) -> Result<Self, ModelError> {
        Self::parse_values(configured, auth_token, false)
    }

    pub(super) fn for_discovery(configured: &str, auth_token: &str) -> Result<Self, ModelError> {
        Self::parse_values(configured, auth_token, true)
    }

    fn parse_values(
        configured: &str,
        auth_token: &str,
        discovery: bool,
    ) -> Result<Self, ModelError> {
        let authorization = bearer_header(auth_token)?;
        let mut positions = HashMap::new();
        let mut entries = Vec::new();
        for (name, value) in configured.lines().filter_map(|line| line.split_once(':')) {
            let name = name.trim();
            let value = value.trim();
            let position = *positions.entry(name).or_insert(entries.len());
            if position == entries.len() {
                entries.push((name, value));
            } else {
                entries[position].1 = value;
            }
        }
        let total = entries.len();
        let mut values = HeaderMap::new();
        for (index, (name, value)) in entries.into_iter().enumerate() {
            let invalid = |reason: &str| {
                ModelError::Protocol(format!(
                    "Invalid {CUSTOM_HEADERS_ENV}: distinct header {} of {total}: {reason}",
                    index + 1
                ))
            };
            let name =
                HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid("invalid name"))?;
            let bytes = header_bytes(value)
                .map_err(|position| invalid(&format!("invalid value at character {position}")))?;
            let mut value =
                HeaderValue::from_bytes(&bytes).map_err(|_| invalid("invalid value"))?;
            if name == CONTENT_LENGTH || name == TRANSFER_ENCODING {
                return Err(invalid("request framing is set by the HTTP client"));
            }
            let include = if discovery {
                !value.is_empty()
            } else {
                name != CONTENT_TYPE && name.as_str() != "anthropic-beta"
            };
            if include {
                value.set_sensitive(true);
                values.insert(name, value);
            }
        }
        if let Some(authorization) = authorization {
            values.entry(AUTHORIZATION).or_insert(authorization);
        }
        Ok(Self { values })
    }

    pub(super) fn authenticates(&self) -> bool {
        [AUTHORIZATION.as_str(), "x-api-key"]
            .into_iter()
            .any(|name| self.values.get(name).is_some_and(|value| !value.is_empty()))
    }

    pub(super) fn add_generated(&mut self, headers: &[(String, String)]) -> Result<(), ModelError> {
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
                ModelError::Protocol(format!("customHeadersHelper: invalid header name {name:?}"))
            })?;
            let mut value = HeaderValue::from_str(value).map_err(|_| {
                ModelError::Protocol(format!("customHeadersHelper: invalid value for {name}"))
            })?;
            value.set_sensitive(true);
            self.values.insert(name, value);
        }
        Ok(())
    }

    pub(super) fn add_helper_key(
        &mut self,
        key: &str,
        send_api_key: bool,
    ) -> Result<(), ModelError> {
        let invalid = || ModelError::Protocol("apiKeyHelper produced an invalid API key".into());
        if key.is_empty() {
            return Err(invalid());
        }
        let bytes = header_bytes(key).map_err(|_| invalid())?;
        if send_api_key {
            self.add_api_key_bytes(&bytes).map_err(|_| invalid())?;
        }
        if !self.values.contains_key(AUTHORIZATION) {
            let mut authorization = b"Bearer ".to_vec();
            authorization.extend(bytes);
            let mut authorization =
                HeaderValue::from_bytes(&authorization).map_err(|_| invalid())?;
            authorization.set_sensitive(true);
            self.values.insert(AUTHORIZATION, authorization);
        }
        Ok(())
    }

    pub(super) fn add_cloud_api_key(&mut self, key: &str, name: &str) -> Result<(), ModelError> {
        let invalid = || ModelError::Protocol(format!("Invalid {name} API key"));
        let bytes = header_bytes(key).map_err(|_| invalid())?;
        self.add_api_key_bytes(&bytes).map_err(|_| invalid())
    }

    fn add_api_key_bytes(
        &mut self,
        bytes: &[u8],
    ) -> Result<(), reqwest::header::InvalidHeaderValue> {
        let mut api_key = HeaderValue::from_bytes(bytes)?;
        api_key.set_sensitive(true);
        self.values.entry("x-api-key").or_insert(api_key);
        Ok(())
    }

    pub(super) fn redact(&self, mut error: ModelError, api_key: &str) -> ModelError {
        if self.values.is_empty() {
            return error.redact(api_key);
        }
        let mut secrets = vec![api_key.to_owned()];
        for (name, value) in &self.values {
            let value: String = value.as_bytes().iter().copied().map(char::from).collect();
            if name == AUTHORIZATION
                && let Some((scheme, token)) = value.split_once(' ')
                && (scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("basic"))
            {
                secrets.push(token.trim().to_owned());
            }
            secrets.push(value);
        }
        secrets.sort_unstable_by_key(|secret| Reverse(secret.len()));
        for secret in secrets {
            error = error.redact(&secret);
        }
        error
    }
}

fn header_bytes(value: &str) -> Result<Vec<u8>, usize> {
    value
        .chars()
        .enumerate()
        .map(|(index, character)| {
            u8::try_from(u32::from(character))
                .ok()
                .filter(|byte| *byte == b'\t' || *byte >= b' ' && *byte != 0x7f)
                .ok_or(index + 1)
        })
        .collect()
}

fn bearer_header(token: &str) -> Result<Option<HeaderValue>, ModelError> {
    if token.is_empty() {
        return Ok(None);
    }
    let invalid = |reason: &str| {
        ModelError::Protocol(format!(
            "Invalid Authorization header value from {AUTH_TOKEN_ENV}: {reason}"
        ))
    };
    let token = header_bytes(token)
        .map_err(|position| invalid(&format!("invalid character at position {position}")))?;
    let mut value = b"Bearer ".to_vec();
    value.extend(token);
    let mut value = HeaderValue::from_bytes(&value).map_err(|_| invalid("invalid header value"))?;
    value.set_sensitive(true);
    Ok(Some(value))
}

pub fn gateway_headers_authenticate(
    configured: &str,
    auth_token: &str,
) -> Result<bool, ModelError> {
    Ok(CustomHeaders::parse(configured, auth_token)?.authenticates())
}

pub(super) fn same_origin(from: &reqwest::Url, to: &reqwest::Url) -> bool {
    from.origin() == to.origin()
}
