use std::sync::Arc;
use std::time::Duration;

use noa_code_core::ModelError;
use reqwest::header::{CONTENT_TYPE, HeaderValue};
use reqwest::{Client, RequestBuilder, StatusCode, Url};
use serde_json::Value;
use tokio::io::AsyncReadExt;

use super::{ApiKeyHelper, LoadedKey, MAX_OUTPUT, unix_seconds};

const RESOURCE: &str = "https://ai.azure.com";
const SCOPE: &str = "https://ai.azure.com/.default";
const PUBLIC_AUTHORITY: &str = "https://login.microsoftonline.com";
const IMDS: &str = "http://169.254.169.254/metadata/identity/oauth2/token";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Credential {
    Environment,
    Workload,
    Managed,
    AzureCli,
    PowerShell,
    DeveloperCli,
}

impl Credential {
    const CLOUD: &[Self] = &[Self::Environment, Self::Workload, Self::Managed];
    const DEV: &[Self] = &[Self::AzureCli, Self::PowerShell, Self::DeveloperCli];
    const DEFAULT: &[Self] = &[
        Self::Environment,
        Self::Workload,
        Self::Managed,
        Self::AzureCli,
        Self::PowerShell,
        Self::DeveloperCli,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Environment => "EnvironmentCredential",
            Self::Workload => "WorkloadIdentityCredential",
            Self::Managed => "ManagedIdentityCredential",
            Self::AzureCli => "AzureCliCredential",
            Self::PowerShell => "AzurePowerShellCredential",
            Self::DeveloperCli => "AzureDeveloperCliCredential",
        }
    }
}

pub(super) async fn token(helper: &ApiKeyHelper) -> Result<LoadedKey, ModelError> {
    let selected = env("AZURE_TOKEN_CREDENTIALS");
    let credentials = chain(selected.as_deref())?;
    for &credential in credentials {
        let key = match credential {
            Credential::Environment | Credential::Workload => exchange(credential).await?,
            Credential::Managed => managed_identity(credentials.len() == 1).await?,
            _ => developer_token(helper, credential).await.ok(),
        };
        if let Some(key) = key {
            return Ok(key);
        }
    }
    Err(ModelError::Protocol(format!(
        "no Azure access token available from {}",
        credentials
            .iter()
            .map(|credential| credential.name())
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

fn chain(selected: Option<&str>) -> Result<&'static [Credential], ModelError> {
    match selected.map(str::trim).filter(|value| !value.is_empty()) {
        None => Ok(Credential::DEFAULT),
        Some(value) if value.eq_ignore_ascii_case("prod") => Ok(Credential::CLOUD),
        Some(value) if value.eq_ignore_ascii_case("dev") => Ok(Credential::DEV),
        Some(value) => Credential::DEFAULT
            .iter()
            .position(|credential| credential.name().eq_ignore_ascii_case(value))
            .map(|index| &Credential::DEFAULT[index..index + 1])
            .ok_or_else(|| ModelError::Protocol("invalid AZURE_TOKEN_CREDENTIALS".into())),
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn client(local: bool, timeout: Duration) -> Result<Client, ModelError> {
    let builder = Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none());
    let builder = if local { builder.no_proxy() } else { builder };
    builder
        .build()
        .map_err(|_| ModelError::Protocol("could not initialize the Azure token client".into()))
}

async fn exchange(credential: Credential) -> Result<Option<LoadedKey>, ModelError> {
    let (Some(tenant), Some(client_id)) = (env("AZURE_TENANT_ID"), env("AZURE_CLIENT_ID")) else {
        return Ok(None);
    };
    let proof = if credential == Credential::Environment {
        let Some(secret) = env("AZURE_CLIENT_SECRET") else {
            return Ok(None);
        };
        Proof::Secret(secret)
    } else {
        let Some(path) =
            std::env::var_os("AZURE_FEDERATED_TOKEN_FILE").filter(|path| !path.is_empty())
        else {
            return Ok(None);
        };
        let error = || auth_error(credential, "could not read the projected token");
        let mut assertion = String::new();
        tokio::fs::File::open(path)
            .await
            .map_err(|_| error())?
            .take(MAX_OUTPUT + 1)
            .read_to_string(&mut assertion)
            .await
            .map_err(|_| error())?;
        if assertion.len() as u64 > MAX_OUTPUT || assertion.trim().is_empty() {
            return Err(auth_error(credential, "invalid projected token"));
        }
        Proof::Assertion(assertion)
    };
    let authority = env("AZURE_AUTHORITY_HOST");
    let http = client(false, Duration::from_secs(15))?;
    let request = exchange_request(
        &http,
        authority.as_deref().unwrap_or(PUBLIC_AUTHORITY),
        &tenant,
        &client_id,
        &proof,
    )?;
    request_token(request, credential, false).await
}

enum Proof {
    Secret(String),
    Assertion(String),
}

fn exchange_request(
    http: &Client,
    authority: &str,
    tenant: &str,
    client_id: &str,
    proof: &Proof,
) -> Result<RequestBuilder, ModelError> {
    let mut endpoint = Url::parse(authority)
        .ok()
        .filter(|url| {
            url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or_else(|| ModelError::Protocol("invalid AZURE_AUTHORITY_HOST".into()))?;
    if tenant.is_empty()
        || !tenant
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-.".contains(&byte))
        || !tenant.bytes().any(|byte| byte.is_ascii_alphanumeric())
    {
        return Err(ModelError::Protocol("invalid AZURE_TENANT_ID".into()));
    }
    endpoint
        .path_segments_mut()
        .expect("HTTPS authority")
        .pop_if_empty()
        .extend([tenant, "oauth2", "v2.0", "token"]);
    let mut form = endpoint.clone();
    {
        let mut fields = form.query_pairs_mut();
        fields.extend_pairs([
            ("client_id", client_id),
            ("grant_type", "client_credentials"),
            ("scope", SCOPE),
        ]);
        match proof {
            Proof::Secret(secret) => {
                fields.append_pair("client_secret", secret);
            }
            Proof::Assertion(assertion) => {
                fields
                    .append_pair(
                        "client_assertion_type",
                        "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
                    )
                    .append_pair("client_assertion", assertion.trim());
            }
        }
    }
    Ok(http
        .post(endpoint)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form.query().expect("OAuth form fields").to_owned()))
}

async fn managed_identity(required: bool) -> Result<Option<LoadedKey>, ModelError> {
    let endpoint = env("IDENTITY_ENDPOINT");
    let identity_header = env("IDENTITY_HEADER");
    let app_service = match (endpoint.as_deref(), identity_header.as_deref()) {
        (Some(endpoint), Some(header)) => Some((endpoint, header)),
        (None, None) => None,
        _ => {
            return Err(auth_error(
                Credential::Managed,
                "incomplete platform identity configuration",
            ));
        }
    };
    let client_id = env("AZURE_CLIENT_ID");
    let timeout = if app_service.is_some() || required {
        10
    } else {
        1
    };
    let http = client(true, Duration::from_secs(timeout))?;
    let request = managed_request(&http, app_service, client_id.as_deref())?;
    request_token(
        request,
        Credential::Managed,
        app_service.is_none() && !required,
    )
    .await
}

fn managed_request(
    http: &Client,
    app_service: Option<(&str, &str)>,
    client_id: Option<&str>,
) -> Result<RequestBuilder, ModelError> {
    let error = |detail| auth_error(Credential::Managed, detail);
    let (endpoint, version) = match app_service {
        Some((endpoint, _)) => (endpoint, "2019-08-01"),
        None => (IMDS, "2018-02-01"),
    };
    let mut endpoint = Url::parse(endpoint)
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && url.host_str().is_some_and(local_host)
        })
        .ok_or_else(|| error("invalid local identity endpoint"))?;
    {
        let mut query = endpoint.query_pairs_mut();
        query.extend_pairs([("api-version", version), ("resource", RESOURCE)]);
        if let Some(id) = client_id {
            query.append_pair("client_id", id);
        }
    }
    let request = http.get(endpoint);
    if let Some((_, header)) = app_service {
        let mut value =
            HeaderValue::from_str(header).map_err(|_| error("invalid identity header"))?;
        value.set_sensitive(true);
        Ok(request.header("X-IDENTITY-HEADER", value))
    } else {
        Ok(request.header("Metadata", "true"))
    }
}

fn local_host(host: &str) -> bool {
    match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
        }
        Err(_) => host == "localhost",
    }
}

async fn request_token(
    request: RequestBuilder,
    credential: Credential,
    probing_imds: bool,
) -> Result<Option<LoadedKey>, ModelError> {
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) if probing_imds && (error.is_connect() || error.is_timeout()) => {
            return Ok(None);
        }
        Err(_) => return Err(auth_error(credential, "token request failed")),
    };
    let status = response.status();
    if probing_imds && matches!(status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND) {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(auth_error(
            credential,
            &format!("token endpoint returned HTTP {}", status.as_u16()),
        ));
    }
    let mut response = response;
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| auth_error(credential, "invalid token response"))?
    {
        if data.len() as u64 + chunk.len() as u64 > MAX_OUTPUT {
            return Err(auth_error(
                credential,
                "token response exceeded the size limit",
            ));
        }
        data.extend_from_slice(&chunk);
    }
    json_token(&data, "access_token", credential).map(Some)
}

async fn developer_token(
    helper: &ApiKeyHelper,
    credential: Credential,
) -> Result<LoadedKey, ModelError> {
    match credential {
        Credential::AzureCli => {
            let output = helper
                .read_process(
                    "az",
                    &[
                        "account",
                        "get-access-token",
                        "--scope",
                        SCOPE,
                        "--query",
                        "accessToken",
                        "--output",
                        "tsv",
                        "--only-show-errors",
                    ],
                )
                .await?;
            validate_token(output.trim(), credential)
        }
        Credential::PowerShell => {
            let output = helper.read_process("pwsh", &[
                "-NoProfile", "-NonInteractive", "-Command",
                "$ErrorActionPreference = 'Stop'; $token = (Get-AzAccessToken -ResourceUrl 'https://ai.azure.com').Token; if ($token -is [System.Security.SecureString]) { $token | ConvertFrom-SecureString -AsPlainText } else { $token }",
            ]).await?;
            validate_token(output.trim(), credential)
        }
        Credential::DeveloperCli => {
            let output = helper
                .read_process(
                    "azd",
                    &[
                        "auth",
                        "token",
                        "--output",
                        "json",
                        "--no-prompt",
                        "--scope",
                        SCOPE,
                    ],
                )
                .await?;
            json_token(output.as_bytes(), "token", credential)
        }
        _ => unreachable!("developer credential"),
    }
}

fn json_token(data: &[u8], key: &str, credential: Credential) -> Result<LoadedKey, ModelError> {
    let invalid = || auth_error(credential, "invalid token response");
    let response: Value = serde_json::from_slice(data).map_err(|_| invalid())?;
    let mut token = validate_token(response[key].as_str().ok_or_else(invalid)?, credential)?;
    let seconds = |key| {
        let field = &response[key];
        field.as_u64().or_else(|| field.as_str()?.parse().ok())
    };
    token.expires_at = seconds("expires_on")
        .or_else(|| seconds("expires_in").and_then(|lifetime| unix_seconds().checked_add(lifetime)))
        .or(token.expires_at);
    if token
        .expires_at
        .is_some_and(|expiry| expiry <= unix_seconds())
    {
        return Err(auth_error(credential, "received an expired access token"));
    }
    Ok(token)
}

fn validate_token(value: &str, credential: Credential) -> Result<LoadedKey, ModelError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(auth_error(credential, "invalid access token"));
    }
    Ok(LoadedKey::new(Arc::from(value)))
}

fn auth_error(credential: Credential, detail: &str) -> ModelError {
    ModelError::Protocol(format!("{}: {detail}", credential.name()))
}

use std::net::IpAddr;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn credential_selection_preserves_production_and_developer_order() {
        use Credential::*;
        assert_eq!(
            chain(None).unwrap(),
            &[
                Environment,
                Workload,
                Managed,
                AzureCli,
                PowerShell,
                DeveloperCli
            ]
        );
        assert_eq!(
            chain(Some("pROD")).unwrap(),
            &[Environment, Workload, Managed]
        );
        assert_eq!(
            chain(Some(" dev ")).unwrap(),
            &[AzureCli, PowerShell, DeveloperCli]
        );
        assert_eq!(
            chain(Some("WorkloadIdentityCredential")).unwrap(),
            &[Workload]
        );
        assert!(chain(Some("unsupported-credential")).is_err());
    }

    #[test]
    fn entra_exchanges_secrets_and_assertions_in_the_oauth_form() {
        let client = Client::new();
        for (proof, expected_field, omitted_field) in [
            (
                Proof::Secret("example+& value".into()),
                "client_secret",
                "client_assertion",
            ),
            (
                Proof::Assertion("example+& value\n".into()),
                "client_assertion",
                "client_secret",
            ),
        ] {
            let request = exchange_request(
                &client,
                PUBLIC_AUTHORITY,
                "tenant.onmicrosoft.com",
                "fixture-client",
                &proof,
            )
            .unwrap()
            .build()
            .unwrap();
            assert_eq!(request.method(), reqwest::Method::POST);
            assert_eq!(
                request.url().as_str(),
                "https://login.microsoftonline.com/tenant.onmicrosoft.com/oauth2/v2.0/token"
            );
            assert_eq!(
                request.headers()[CONTENT_TYPE],
                "application/x-www-form-urlencoded"
            );
            let raw = request.body().unwrap().as_bytes().unwrap();
            let mut form = request.url().clone();
            form.set_query(Some(std::str::from_utf8(raw).unwrap()));
            let fields: BTreeMap<_, _> = form.query_pairs().collect();
            assert_eq!(fields["grant_type"], "client_credentials");
            assert_eq!(fields["client_id"], "fixture-client");
            assert_eq!(fields["scope"], "https://ai.azure.com/.default");
            assert_eq!(fields[expected_field], "example+& value");
            assert!(!fields.contains_key(omitted_field));
            if expected_field == "client_assertion" {
                assert_eq!(
                    fields["client_assertion_type"],
                    "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
                );
            }
        }
        for (authority, tenant) in [
            ("http://login.microsoftonline.com", "tenant"),
            ("https://login.microsoftonline.com", "../tenant"),
            ("https://login.microsoftonline.com", ".."),
        ] {
            assert!(
                exchange_request(
                    &client,
                    authority,
                    tenant,
                    "fixture-client",
                    &Proof::Secret("example".into())
                )
                .is_err()
            );
        }
    }

    #[test]
    fn managed_identity_uses_platform_local_endpoints_and_the_foundry_resource() {
        let client = Client::new();
        let request = managed_request(
            &client,
            Some(("http://127.0.0.1:1234/msi/token", "header-fixture")),
            Some("fixture-client"),
        )
        .unwrap()
        .build()
        .unwrap();
        assert_eq!(request.method(), reqwest::Method::GET);
        assert_eq!(request.url().path(), "/msi/token");
        let fields: BTreeMap<_, _> = request.url().query_pairs().collect();
        assert_eq!(fields["resource"], "https://ai.azure.com");
        assert_eq!(fields["client_id"], "fixture-client");
        assert_eq!(fields["api-version"], "2019-08-01");
        assert_eq!(request.headers()["x-identity-header"], "header-fixture");
        assert!(request.headers()["x-identity-header"].is_sensitive());
        assert!(!request.headers().contains_key("metadata"));

        let imds = managed_request(&client, None, None)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(imds.url().host_str(), Some("169.254.169.254"));
        let fields: BTreeMap<_, _> = imds.url().query_pairs().collect();
        assert_eq!(fields["resource"], "https://ai.azure.com");
        assert_eq!(fields["api-version"], "2018-02-01");
        assert!(!fields.contains_key("client_id"));
        assert_eq!(imds.headers()["metadata"], "true");
        assert!(!imds.headers().contains_key("x-identity-header"));
        assert!(
            managed_request(
                &client,
                Some(("https://identity.example.org/token", "header-fixture")),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn native_token_expiration_and_malformed_responses_never_expose_the_token() {
        let token = json_token(
            br#"{"access_token":"fixture-key","expires_on":"4000000000"}"#,
            "access_token",
            Credential::Managed,
        )
        .unwrap();
        assert_eq!(token.token.as_ref(), "fixture-key");
        assert_eq!(token.expires_at, Some(4_000_000_000));
        for (body, expected) in [
            (
                br#"{"access_token":"fixture-key","expires_on":"1"}"#.as_slice(),
                "expired access token",
            ),
            (
                br#"{"access_token":"fixture-key\nvalue"}"#.as_slice(),
                "invalid access token",
            ),
            (
                br#"{"error":"fixture-key"}"#.as_slice(),
                "invalid token response",
            ),
        ] {
            let error = json_token(body, "access_token", Credential::Managed)
                .err()
                .unwrap()
                .to_string();
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("fixture-key"), "{error}");
        }
    }
}
