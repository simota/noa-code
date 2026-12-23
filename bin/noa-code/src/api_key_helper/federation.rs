use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use noa_code_core::ModelError;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;
use tokio::time::Instant;

const RULE: &str = "ANTHROPIC_FEDERATION_RULE_ID";
const ORGANIZATION: &str = "ANTHROPIC_ORGANIZATION_ID";
const SERVICE_ACCOUNT: &str = "ANTHROPIC_SERVICE_ACCOUNT_ID";
const WORKSPACE: &str = "ANTHROPIC_WORKSPACE_ID";
const IDENTITY_TOKEN: &str = "ANTHROPIC_IDENTITY_TOKEN";
const IDENTITY_FILE: &str = "ANTHROPIC_IDENTITY_TOKEN_FILE";
const MAX_ASSERTION: usize = 16 * 1024;
const MAX_RESPONSE: usize = 64 * 1024;
const TOKEN_ENDPOINT: &str = "https://api.anthropic.com/v1/oauth/token";

#[derive(PartialEq, Eq)]
pub(crate) struct Configuration {
    profile: Option<String>,
    organization: String,
    rule: String,
    workspace: Option<String>,
    service_account: Option<String>,
    assertion: Assertion,
}

#[derive(PartialEq, Eq)]
enum Assertion {
    Literal(String),
    File(PathBuf),
}

pub(super) struct Source {
    pub(super) configuration: Configuration,
    cached: Mutex<Option<Cached>>,
}

struct Cached {
    token: Arc<str>,
    refresh: Instant,
    mandatory: Instant,
}

struct Token {
    access_token: String,
    token_type: String,
    expires_in: u64,
}

impl Token {
    fn parse(body: &[u8]) -> Result<Self, ModelError> {
        let invalid = || failure("invalid token exchange response");
        let value: Value = serde_json::from_slice(body).map_err(|_| invalid())?;
        let text = |key: &str| value[key].as_str().map(str::to_owned).ok_or_else(invalid);
        Ok(Self {
            access_token: text("access_token")?,
            token_type: text("token_type")?,
            expires_in: value["expires_in"].as_u64().ok_or_else(invalid)?,
        })
    }
}

impl Configuration {
    pub(super) fn from_environment(
        env: &impl Fn(&str) -> Option<OsString>,
    ) -> Result<Option<Self>, String> {
        let (Some(organization), Some(rule)) = (setting(env, ORGANIZATION), setting(env, RULE))
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            profile: None,
            organization,
            rule,
            workspace: setting(env, WORKSPACE),
            service_account: setting(env, SERVICE_ACCOUNT),
            assertion: Assertion::from_environment(env)?,
        }))
    }

    pub(super) fn from_profile(
        name: String,
        profile: &Value,
        env: &impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, String> {
        let auth = &profile["authentication"];
        let profile_value = |value: &Value, key: &str| {
            value
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .or_else(|| setting(env, key))
        };
        let assertion = match auth.get("identity_token") {
            None => Assertion::from_environment(env)?,
            Some(value) if value["source"] == "file" => Assertion::File(
                value["path"]
                    .as_str()
                    .filter(|path| !path.is_empty())
                    .ok_or_else(|| {
                        "Anthropic profile is missing its identity token file".to_owned()
                    })?
                    .into(),
            ),
            Some(_) => return Err("Unsupported identity token source in Anthropic profile".into()),
        };
        Ok(Self {
            profile: Some(name),
            organization: profile_value(&profile["organization_id"], ORGANIZATION).ok_or_else(
                || format!("Set organization_id in the Anthropic profile or {ORGANIZATION}"),
            )?,
            rule: profile_value(&auth["federation_rule_id"], RULE).ok_or_else(|| {
                format!("Set federation_rule_id in the Anthropic profile or {RULE}")
            })?,
            service_account: profile_value(&auth["service_account_id"], SERVICE_ACCOUNT),
            workspace: profile_value(&profile["workspace_id"], WORKSPACE),
            assertion,
        })
    }

    pub(crate) fn label(&self) -> &str {
        self.profile.as_deref().unwrap_or("env-quad")
    }

    async fn request(&self, client: &reqwest::Client) -> Result<reqwest::Request, ModelError> {
        let contents;
        let assertion = match &self.assertion {
            Assertion::Literal(value) => value.as_str(),
            Assertion::File(path) => {
                let mut file = tokio::fs::File::open(path)
                    .await
                    .map_err(|_| failure("cannot open the identity token file"))?;
                let mut text = String::new();
                (&mut file)
                    .take((MAX_ASSERTION + 3) as u64)
                    .read_to_string(&mut text)
                    .await
                    .map_err(|_| failure("cannot read the identity token file"))?;
                contents = text;
                &contents
            }
        };
        let trimmed = assertion.trim();
        if trimmed.is_empty()
            || assertion.len() > MAX_ASSERTION + 2
            || trimmed.len() > MAX_ASSERTION
            || !trimmed.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(failure("invalid identity token"));
        }
        let mut body = json!({
            "grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer",
            "assertion": trimmed,
            "organization_id": self.organization,
            "federation_rule_id": self.rule,
        });
        if let Some(service_account) = &self.service_account {
            body["service_account_id"] = json!(service_account);
        }
        if let Some(workspace) = &self.workspace {
            body["workspace_id"] = json!(workspace);
        }
        client
            .post(TOKEN_ENDPOINT)
            .json(&body)
            .build()
            .map_err(|_| failure("cannot build the token exchange request"))
    }

    async fn exchange(&self) -> Result<Token, ModelError> {
        let exchange = async {
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| failure("cannot initialize the HTTP client"))?;
            let request = self.request(&client).await?;
            let mut response = client
                .execute(request)
                .await
                .map_err(|_| failure("cannot reach the token exchange endpoint"))?;
            if !response.status().is_success() {
                return Err(failure(&format!(
                    "token exchange returned HTTP {}",
                    response.status().as_u16()
                )));
            }
            let mut body = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| failure("cannot read the token exchange response"))?
            {
                if body.len() + chunk.len() > MAX_RESPONSE {
                    return Err(failure("token exchange response exceeds the size limit"));
                }
                body.extend_from_slice(&chunk);
            }
            Token::parse(&body)
        };
        tokio::time::timeout(Duration::from_secs(15), exchange)
            .await
            .map_err(|_| failure("token exchange timed out"))?
    }
}

impl Source {
    pub(super) fn new(configuration: Configuration) -> Self {
        Self {
            configuration,
            cached: Mutex::new(None),
        }
    }

    pub(super) async fn key(&self, rejected: Option<Arc<str>>) -> Result<Arc<str>, ModelError> {
        self.key_with(rejected, self.configuration.exchange()).await
    }

    async fn key_with(
        &self,
        rejected: Option<Arc<str>>,
        exchange: impl Future<Output = Result<Token, ModelError>>,
    ) -> Result<Arc<str>, ModelError> {
        let mut cached = self.cached.lock().await;
        if let Some(token) = cached.as_ref() {
            if rejected
                .as_ref()
                .is_some_and(|rejected| Arc::ptr_eq(rejected, &token.token))
            {
                *cached = None;
            } else if Instant::now() < token.refresh {
                return Ok(token.token.clone());
            }
        }
        let token = match exchange.await.and_then(Cached::from_response) {
            Ok(token) => token,
            Err(error) => {
                if let Some(token) = cached.as_mut()
                    && Instant::now() < token.mandatory
                {
                    token.refresh = (Instant::now() + Duration::from_secs(15)).min(token.mandatory);
                    return Ok(token.token.clone());
                }
                return Err(error);
            }
        };
        let key = token.token.clone();
        *cached = Some(token);
        Ok(key)
    }
}

impl Cached {
    fn from_response(response: Token) -> Result<Self, ModelError> {
        let token = response.access_token;
        if !response.token_type.eq_ignore_ascii_case("Bearer")
            || !(1..=86_400).contains(&response.expires_in)
            || token.is_empty()
            || !token.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(failure(
                "invalid access token in the token exchange response",
            ));
        }
        let now = Instant::now();
        let lifetime = Duration::from_secs(response.expires_in);
        let expires = now + lifetime;
        Ok(Self {
            token: Arc::from(token),
            refresh: expires - Duration::from_secs(120).min(lifetime / 2),
            mandatory: expires - Duration::from_secs(30).min(lifetime / 4),
        })
    }
}

impl Assertion {
    fn from_environment(env: &impl Fn(&str) -> Option<OsString>) -> Result<Self, String> {
        if let Some(path) = env(IDENTITY_FILE).filter(|path| !path.is_empty()) {
            Ok(Self::File(path.into()))
        } else {
            setting(env, IDENTITY_TOKEN)
                .map(Self::Literal)
                .ok_or_else(|| format!("Set {IDENTITY_FILE} or {IDENTITY_TOKEN}"))
        }
    }
}

fn setting(env: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<String> {
    env(key)
        .and_then(|value| value.into_string().ok())
        .filter(|value| !value.is_empty())
}

fn failure(detail: &str) -> ModelError {
    ModelError::Protocol(format!("Workload Identity Federation: {detail}"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use super::*;
    use crate::api_key_helper::{ApiKeyHelper, profile::Profile};

    #[tokio::test]
    async fn named_profile_overrides_environment_and_exchange_rereads_the_projected_token() {
        let root = std::env::temp_dir().join(crate::managed_sessions::random_session_id().unwrap());
        fs::create_dir_all(root.join("configs")).unwrap();
        let token_file = root.join("oidc-fixture");
        fs::write(&token_file, "fixture.first.signature\n").unwrap();
        fs::write(
            root.join("configs/ci.json"),
            json!({
                "version": "1.0",
                "authentication": {
                    "type": "oidc_federation",
                    "federation_rule_id": "fdrl_profile",
                    "identity_token": {"source": "file", "path": token_file},
                },
                "organization_id": "organization-profile",
                "workspace_id": "wrkspc_profile",
            })
            .to_string(),
        )
        .unwrap();
        let mut env = BTreeMap::from([
            ("ANTHROPIC_CONFIG_DIR", root.clone().into_os_string()),
            ("ANTHROPIC_PROFILE", "ci".into()),
            (RULE, "fdrl_environment".into()),
            (ORGANIZATION, "organization-environment".into()),
            (WORKSPACE, "wrkspc_environment".into()),
            (SERVICE_ACCOUNT, "svac_environment".into()),
            (IDENTITY_TOKEN, "ambient.assertion.fixture".into()),
        ]);
        let load = || match Profile::load(|key| env.get(key).cloned(), || None)
            .unwrap()
            .unwrap()
        {
            Profile::Federation(configuration) => *configuration,
            _ => panic!("expected a federation profile"),
        };
        let config = load();
        assert_eq!(config.label(), "ci");
        let client = reqwest::Client::new();
        for token in ["fixture.first.signature", "fixture.rotated.signature"] {
            fs::write(&token_file, format!("{token}\n")).unwrap();
            let request = config.request(&client).await.unwrap();
            assert_eq!(request.url().as_str(), TOKEN_ENDPOINT);
            assert_eq!(request.method(), reqwest::Method::POST);
            let body: Value =
                serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(
                body,
                json!({
                    "grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer",
                    "assertion": token,
                    "organization_id": "organization-profile",
                    "federation_rule_id": "fdrl_profile",
                    "workspace_id": "wrkspc_profile",
                    "service_account_id": "svac_environment",
                })
            );
        }
        let one = ApiKeyHelper::federated(config);
        let two = ApiKeyHelper::federated(load());
        assert!(Arc::ptr_eq(&one, &two));
        assert!(one.encode().is_null());
        assert!(!noa_code_anthropic::ApiKeySource::sends_api_key(
            one.as_ref()
        ));
        let super::super::Command::Federation(source) = &one.command else {
            panic!("expected a federation token source");
        };
        source
            .key_with(None, async {
                Ok(Token {
                    access_token: "access-token-fixture".into(),
                    token_type: "Bearer".into(),
                    expires_in: 3600,
                })
            })
            .await
            .unwrap();
        let mut api =
            crate::providers::Api::new(String::new(), noa_code_anthropic::DEFAULT_BASE_URL.into());
        api.key_helper = Some(one);
        let frame = api
            .gateway_snapshot()
            .with_worker_token()
            .await
            .unwrap()
            .encode();
        assert_eq!(frame["auth_token"], "access-token-fixture");
        assert!(frame["api_key_helper"].is_null());
        assert!(!frame.to_string().contains("fixture.rotated.signature"));

        env.remove("ANTHROPIC_PROFILE");
        fs::write(root.join("active_config"), "ci\n").unwrap();
        let load = |env: &BTreeMap<&str, OsString>| match Profile::load(
            |key| env.get(key).cloned(),
            || None,
        )
        .unwrap()
        .unwrap()
        {
            Profile::Federation(configuration) => *configuration,
            _ => panic!("expected a federation profile"),
        };
        assert_eq!(load(&env).label(), "env-quad");
        env.remove(RULE);
        assert_eq!(load(&env).label(), "ci");
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn refresh_uses_a_valid_cache_until_mandatory_and_never_reuses_a_rejected_token() {
        let source = Source::new(Configuration {
            profile: None,
            organization: "organization-fixture".into(),
            rule: "fdrl_fixture".into(),
            workspace: None,
            service_account: None,
            assertion: Assertion::Literal("oidc.assertion.fixture".into()),
        });
        let make = |token: &str| Token {
            access_token: token.into(),
            token_type: "Bearer".into(),
            expires_in: 3600,
        };
        let first = source
            .key_with(None, async { Ok(make("first-fixture")) })
            .await
            .unwrap();
        let reused = source
            .key_with(None, async { panic!("current token should be reused") })
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &reused));
        source.cached.lock().await.as_mut().unwrap().refresh = Instant::now();
        let fallback = source
            .key_with(None, async { Err(failure("unreachable")) })
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &fallback));
        let error = source
            .key_with(Some(first), async { Err(failure("unreachable")) })
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "protocol: Workload Identity Federation: unreachable"
        );
        let second = source
            .key_with(None, async { Ok(make("second-fixture")) })
            .await
            .unwrap();
        {
            let mut cache = source.cached.lock().await;
            let cached = cache.as_mut().unwrap();
            cached.refresh = Instant::now();
            cached.mandatory = Instant::now();
        }
        assert!(
            source
                .key_with(None, async { Err(failure("unreachable")) })
                .await
                .is_err()
        );
        let third = source
            .key_with(None, async { Ok(make("third-fixture")) })
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&second, &third));
    }

    #[test]
    fn malformed_exchange_responses_do_not_include_returned_token_values() {
        let body =
            br#"{"access_token":"private-fixture","token_type":"Bearer","expires_in":"invalid"}"#;
        let error = Token::parse(body).err().unwrap().to_string();
        assert!(error.contains("invalid token exchange response"));
        assert!(!error.contains("private-fixture"));
        let body = br#"{"access_token":"private-fixture","token_type":"Basic","expires_in":3600}"#;
        let token = Token::parse(body).unwrap();
        let error = Cached::from_response(token).err().unwrap().to_string();
        assert!(error.contains("invalid access token"));
        assert!(!error.contains("private-fixture"));
    }
}
