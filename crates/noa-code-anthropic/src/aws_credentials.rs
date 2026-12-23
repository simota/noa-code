mod chain;
mod command;
mod ini;
mod sso;
mod sts;
mod timestamp;

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use noa_code_core::ModelError;
use tokio::sync::Mutex;

use crate::sigv4::{self, Scope};

const AWS_CHAIN_RESOLVE_TIMEOUT_MS: &str = "CLAUDE_CODE_AWS_CHAIN_RESOLVE_TIMEOUT_MS";
const SKIP_AWS_CRED_CACHE: &str = "CLAUDE_CODE_SKIP_AWS_CRED_CACHE";
pub const AWS_CHAIN_ENVIRONMENT: [&str; 12] = [
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_PROFILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
    "AWS_REGION",
    "AWS_DEFAULT_REGION",
    "AWS_ENDPOINT_URL_STS",
    "AWS_ENDPOINT_URL_SSO",
    AWS_CHAIN_RESOLVE_TIMEOUT_MS,
    SKIP_AWS_CRED_CACHE,
];
const DEFAULT_RESOLVE_TIMEOUT: Duration = Duration::from_secs(60);
const EXPIRY_MARGIN: Duration = Duration::from_secs(300);
const UNDATED_LIFETIME: Duration = Duration::from_secs(3_600);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const RESOLVE_TIMED_OUT: &str = "AWS default-chain credential resolve timed out";

#[derive(Clone, PartialEq, Eq)]
pub struct AwsCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub expiration: Option<SystemTime>,
}

impl fmt::Debug for AwsCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AwsCredentials")
            .field("expiration", &self.expiration)
            .finish_non_exhaustive()
    }
}

impl AwsCredentials {
    fn expired(&self) -> bool {
        self.expiration
            .is_some_and(|expiration| expiration <= SystemTime::now())
    }

    fn cache_deadline(&self) -> SystemTime {
        match self.expiration {
            Some(expiration) => expiration.checked_sub(EXPIRY_MARGIN).unwrap_or(UNIX_EPOCH),
            None => SystemTime::now() + UNDATED_LIFETIME,
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct AwsAuthConfig {
    pub environment: BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub region: String,
    pub credential_export: Option<String>,
    pub auth_refresh: Option<String>,
}

pub type CommandOutput = Arc<dyn Fn() -> Stdio + Send + Sync>;

pub struct AwsCredentialProvider {
    config: AwsAuthConfig,
    refresh_output: CommandOutput,
    cache: Mutex<Option<(AwsCredentials, SystemTime)>>,
}

impl AwsCredentialProvider {
    pub fn new(config: AwsAuthConfig, refresh_output: CommandOutput) -> Self {
        Self {
            config,
            refresh_output,
            cache: Mutex::new(None),
        }
    }

    pub fn config(&self) -> &AwsAuthConfig {
        &self.config
    }

    pub(crate) async fn sign(&self, request: &mut reqwest::Request) -> Result<(), ModelError> {
        let credentials = self.credentials().await?;
        let region = signing_region(request.url()).unwrap_or(&self.config.region);
        let region = region.to_owned();
        sigv4::sign_request(
            request,
            &credentials,
            &Scope {
                region: &region,
                service: "bedrock",
            },
            SystemTime::now(),
        )
    }

    pub async fn credentials(&self) -> Result<AwsCredentials, ModelError> {
        if self.skips_cache() && self.config.credential_export.is_none() {
            return self.load(None).await;
        }
        let mut cache = self.cache.lock().await;
        if let Some((credentials, deadline)) = cache.as_ref()
            && SystemTime::now() < *deadline
        {
            return Ok(credentials.clone());
        }
        *cache = None;
        let credentials = self.load(self.resolve_limit()).await?;
        *cache = Some((credentials.clone(), credentials.cache_deadline()));
        Ok(credentials)
    }

    pub async fn reject(&self) -> Result<(), ModelError> {
        *self.cache.lock().await = None;
        let Some(refresh) = self.config.auth_refresh.as_deref() else {
            return Ok(());
        };
        if let Ok(credentials) = self.resolve_chain(self.resolve_limit()).await
            && self.caller_identity_valid(&credentials).await
        {
            return Ok(());
        }
        self.run_refresh(refresh).await
    }

    pub async fn verify(&self) -> Result<(), ModelError> {
        let limit = self.configured_limit();
        let timed_out = || {
            let limit = if limit.subsec_millis() == 0 {
                format!("{}s", limit.as_secs())
            } else {
                format!("{}ms", limit.as_millis())
            };
            ModelError::Protocol(format!("Timed out after {limit} waiting for AWS"))
        };
        let credentials = tokio::time::timeout(limit, self.load(None))
            .await
            .map_err(|_| timed_out())??;
        if tokio::time::timeout(limit, self.caller_identity_valid(&credentials))
            .await
            .map_err(|_| timed_out())?
        {
            Ok(())
        } else {
            Err(ModelError::Protocol(
                "AWS STS GetCallerIdentity did not accept these credentials".into(),
            ))
        }
    }

    fn var(&self, key: &str) -> Option<&str> {
        self.config
            .environment
            .get(key)
            .map(String::as_str)
            .filter(|value| !value.trim().is_empty())
    }

    fn skips_cache(&self) -> bool {
        self.var(SKIP_AWS_CRED_CACHE)
            .and_then(noa_code_core::env::switch)
            .unwrap_or(false)
    }

    fn resolve_limit(&self) -> Option<Duration> {
        if self.skips_cache() {
            return None;
        }
        Some(self.configured_limit())
    }

    fn configured_limit(&self) -> Duration {
        self.var(AWS_CHAIN_RESOLVE_TIMEOUT_MS)
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|milliseconds| *milliseconds > 0)
            .map_or(DEFAULT_RESOLVE_TIMEOUT, Duration::from_millis)
    }

    async fn load(&self, limit: Option<Duration>) -> Result<AwsCredentials, ModelError> {
        let export = self.config.credential_export.as_deref();
        let refresh = self.config.auth_refresh.as_deref();
        if let (Some(export), None) = (export, refresh) {
            return self.export(export, limit).await;
        }
        let chain = match (self.resolve_chain(limit).await, refresh) {
            (Ok(credentials), _) if !credentials.expired() => Ok(credentials),
            (Ok(credentials), Some(_)) if self.caller_identity_valid(&credentials).await => {
                Ok(credentials)
            }
            (_, Some(refresh)) => {
                self.run_refresh(refresh).await?;
                self.resolve_chain(limit).await
            }
            (result, None) => result,
        };
        match export {
            Some(export) => self.export(export, limit).await,
            None => chain,
        }
    }

    async fn resolve_chain(&self, limit: Option<Duration>) -> Result<AwsCredentials, ModelError> {
        match limit {
            Some(limit) => tokio::time::timeout(limit, self.chain())
                .await
                .map_err(|_| ModelError::Protocol(RESOLVE_TIMED_OUT.into()))?,
            None => self.chain().await,
        }
    }
}

fn http_client() -> Result<reqwest::Client, ModelError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|_| ModelError::Transport("cannot build the AWS HTTP client".into()))
}

fn aws_domain(region: &str) -> &'static str {
    if region.starts_with("cn-") {
        "amazonaws.com.cn"
    } else {
        "amazonaws.com"
    }
}

fn signing_region(url: &reqwest::Url) -> Option<&str> {
    let mut labels = url.host_str()?.split('.');
    labels.find(|label| matches!(*label, "bedrock-runtime" | "bedrock-runtime-fips"))?;
    labels
        .next()
        .filter(|region| crate::valid_bedrock_region(region))
}

#[cfg(test)]
mod tests;
