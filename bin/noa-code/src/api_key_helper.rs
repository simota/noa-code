mod federation;
mod foundry;
pub(crate) mod profile;

use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use noa_code_anthropic::{ApiKeyFuture, ApiKeySource};
use noa_code_core::ModelError;
use noa_code_tools::ChildGroup;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;
use tokio::time::Instant;

pub(crate) const TTL_ENV: &str = "CLAUDE_CODE_API_KEY_HELPER_TTL_MS";
pub(crate) const DEFAULT_TTL_MS: u64 = 300_000;
const MAX_OUTPUT: u64 = 65_536;

pub(crate) struct ApiKeyHelper {
    command: Command,
    gcp_auth_refresh: Option<String>,
    cwd: PathBuf,
    ttl_ms: u64,
    cache: Mutex<Option<CachedKey>>,
}

enum Command {
    Shell(String),
    FoundryEntra,
    ConsoleBearer(Option<String>),
    Federation(Box<federation::Source>),
}

struct CachedKey {
    key: LoadedKey,
    created: Instant,
}

struct LoadedKey {
    token: Arc<str>,
    expires_at: Option<u64>,
}

impl LoadedKey {
    fn new(token: Arc<str>) -> Self {
        Self {
            expires_at: jwt_expiration(&token),
            token,
        }
    }
}

impl ApiKeyHelper {
    pub(crate) fn new(command: String, cwd: &Path, ttl_ms: u64) -> Self {
        Self::with_command(Command::Shell(command), cwd, ttl_ms)
    }

    pub(crate) fn foundry_entra() -> Self {
        Self::with_command(Command::FoundryEntra, Path::new("/"), DEFAULT_TTL_MS)
    }

    fn console_bearer(directory: &Path, external_profile: Option<String>) -> Self {
        Self::with_command(Command::ConsoleBearer(external_profile), directory, 0)
    }

    pub(crate) fn federated(configuration: federation::Configuration) -> Arc<Self> {
        static SOURCES: std::sync::Mutex<Vec<Weak<ApiKeyHelper>>> =
            std::sync::Mutex::new(Vec::new());
        let mut sources = SOURCES.lock().expect("federation token sources");
        sources.retain(|source| source.strong_count() != 0);
        if let Some(source) = sources.iter().filter_map(Weak::upgrade).find(|helper| {
            matches!(&helper.command, Command::Federation(source) if source.configuration == configuration)
        }) {
            return source;
        }
        let source = Arc::new(Self::with_command(
            Command::Federation(Box::new(federation::Source::new(configuration))),
            Path::new("/"),
            0,
        ));
        sources.push(Arc::downgrade(&source));
        source
    }

    pub(crate) fn is_federated(&self) -> bool {
        matches!(self.command, Command::Federation(_))
    }

    pub(crate) fn profile_status_field(&self) -> Option<(&'static str, String)> {
        match &self.command {
            Command::Federation(source) => Some(("Profile", source.configuration.label().into())),
            Command::ConsoleBearer(name) => {
                Some(crate::console_login::status_field(name.as_deref()))
            }
            _ => None,
        }
    }

    fn with_command(command: Command, cwd: &Path, ttl_ms: u64) -> Self {
        Self {
            command,
            gcp_auth_refresh: None,
            cwd: cwd.to_owned(),
            ttl_ms,
            cache: Mutex::new(None),
        }
    }

    pub(crate) fn encode(&self) -> Value {
        let command = match &self.command {
            Command::Shell(command) => command,
            Command::FoundryEntra => return json!({"kind": "foundry_entra"}),
            Command::ConsoleBearer(name) => {
                let mut value = json!({"kind": "console_bearer", "cwd": self.cwd.as_os_str().as_encoded_bytes()});
                if let Some(name) = name {
                    value["profile"] = json!(name);
                }
                return value;
            }
            Command::Federation(_) => return Value::Null,
        };
        let mut value = json!({
            "command": command,
            "cwd": self.cwd.as_os_str().as_encoded_bytes(),
            "ttl_ms": self.ttl_ms
        });
        if let Some(refresh) = &self.gcp_auth_refresh {
            value["gcp_auth_refresh"] = json!(refresh);
        }
        value
    }

    pub(crate) fn with_gcp_auth_refresh(mut self, command: Option<String>) -> Self {
        self.gcp_auth_refresh = command;
        self
    }

    pub(crate) fn matches(&self, command: &str, cwd: &Path, ttl_ms: u64) -> bool {
        matches!(&self.command, Command::Shell(active) if active == command)
            && self.cwd == cwd
            && self.ttl_ms == ttl_ms
    }

    pub(crate) fn decode(value: &Value) -> Result<Option<Arc<Self>>, io::Error> {
        if value.is_null() {
            return Ok(None);
        }
        if value["kind"] == "foundry_entra" {
            return Ok(Some(Arc::new(Self::foundry_entra())));
        }
        let invalid =
            || io::Error::new(io::ErrorKind::InvalidData, "invalid worker API key helper");
        let cwd: Vec<u8> = serde_json::from_value(value["cwd"].clone()).map_err(|_| invalid())?;
        let cwd = PathBuf::from(OsString::from_vec(cwd));
        if value["kind"] == "console_bearer" {
            let name = serde_json::from_value(value["profile"].clone()).map_err(|_| invalid())?;
            return Ok(Some(Arc::new(Self::console_bearer(&cwd, name))));
        }
        let command = value["command"].as_str().ok_or_else(invalid)?;
        let ttl_ms = value["ttl_ms"].as_u64().ok_or_else(invalid)?;
        let refresh = serde_json::from_value::<Option<String>>(value["gcp_auth_refresh"].clone())
            .map_err(|_| invalid())?;
        Ok(Some(Arc::new(
            Self::new(command.into(), &cwd, ttl_ms).with_gcp_auth_refresh(refresh),
        )))
    }

    async fn refresh_gcp_and_execute(&self, command: &str) -> Result<LoadedKey, ModelError> {
        let error = |detail: &str| ModelError::Protocol(format!("gcpAuthRefresh: {detail}"));
        let mut child = tokio::process::Command::new("/bin/sh")
            .args(["-c", command])
            .current_dir(&self.cwd)
            .process_group(0)
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("CLAUDE_CODE_SESSION_ACCESS_TOKEN")
            .env_remove("AWS_BEARER_TOKEN_BEDROCK")
            .env_remove("ANTHROPIC_AWS_API_KEY")
            .env_remove("ANTHROPIC_IDENTITY_TOKEN")
            .env_remove("ANTHROPIC_IDENTITY_TOKEN_FILE")
            .env_remove("ANTHROPIC_FOUNDRY_API_KEY")
            .env_remove("ANTHROPIC_FOUNDRY_AUTH_TOKEN")
            .env_remove("OPENAI_API_KEY")
            .env_remove("TYPESAFE_API_KEY")
            .stdin(Stdio::null())
            .stdout(auth_output())
            .stderr(auth_output())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| error("cannot start the command"))?;
        let group = ChildGroup::for_child(&child);
        let status = tokio::time::timeout(Duration::from_secs(180), child.wait())
            .await
            .map_err(|_| error("command timed out"))?
            .map_err(|_| error("cannot wait for the command"))?;
        drop(group);
        if !status.success() {
            return Err(error(&format!("command exited with {status}")));
        }
        self.execute().await
    }

    async fn execute(&self) -> Result<LoadedKey, ModelError> {
        let output = match &self.command {
            Command::Shell(command) => self.read_process("/bin/sh", &["-c", command]).await?,
            Command::FoundryEntra => return foundry::token(self).await,
            Command::ConsoleBearer(name) => {
                let (_profile_lock, command) =
                    crate::console_login::token_command(&self.cwd, name.as_deref()).map_err(
                        |error| ModelError::Protocol(format!("Claude Console: {error}")),
                    )?;
                let token = self.read_command(command.into()).await
                    .map_err(|_| ModelError::Protocol(match name {
                        Some(name) => format!("Claude Console token unavailable. Check ant and run ant auth login --profile {name}."),
                        None => "Claude Console token unavailable. Check ant and run noa-code auth login --console.".into(),
                    }))?;
                return crate::providers::parse_anthropic_api_key(token.trim())
                    .ok()
                    .flatten()
                    .map(|token| LoadedKey::new(Arc::from(token)))
                    .ok_or_else(|| {
                        ModelError::Protocol(
                            "Claude Console returned an invalid access token".into(),
                        )
                    });
            }
            Command::Federation(_) => unreachable!("federation maintains its own token cache"),
        };
        crate::providers::parse_anthropic_api_key(output.trim())
            .map_err(|_| helper_error("command output is not a valid API key"))?
            .map(|value| LoadedKey::new(Arc::from(value)))
            .ok_or_else(|| helper_error("command returned an empty API key"))
    }

    async fn read_process(&self, program: &str, args: &[&str]) -> Result<String, ModelError> {
        let mut command = tokio::process::Command::new(program);
        command.args(args).current_dir(&self.cwd);
        self.read_command(command).await
    }

    async fn read_command(
        &self,
        mut command: tokio::process::Command,
    ) -> Result<String, ModelError> {
        let read = async {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .env_remove("ANTHROPIC_IDENTITY_TOKEN")
                .env_remove("ANTHROPIC_IDENTITY_TOKEN_FILE")
                .kill_on_drop(true);
            if matches!(self.command, Command::FoundryEntra) {
                for key in [
                    "AZURE_CLIENT_SECRET",
                    "AZURE_FEDERATED_TOKEN_FILE",
                    "IDENTITY_HEADER",
                    "MSI_SECRET",
                ] {
                    command.env_remove(key);
                }
            }
            read_output(command, helper_error).await
        };
        tokio::time::timeout(Duration::from_secs(60), read)
            .await
            .map_err(|_| helper_error("command timed out"))?
    }
}

impl ApiKeySource for ApiKeyHelper {
    fn sends_api_key(&self) -> bool {
        !matches!(
            self.command,
            Command::ConsoleBearer(_) | Command::Federation(_)
        )
    }

    fn refresh_on_forbidden(&self) -> bool {
        !self.is_federated()
    }

    fn key(&self, rejected: Option<Arc<str>>) -> ApiKeyFuture<'_> {
        Box::pin(async move {
            if let Command::Federation(source) = &self.command {
                return source.key(rejected).await;
            }
            let mut cache = self.cache.lock().await;
            if let Some(cached) = cache.as_ref()
                && rejected
                    .as_ref()
                    .is_none_or(|key| !Arc::ptr_eq(key, &cached.key.token))
                && cached.created.elapsed() < Duration::from_millis(self.ttl_ms)
                && cached
                    .key
                    .expires_at
                    .is_none_or(|expiration| expiration > unix_seconds())
            {
                return Ok(cached.key.token.clone());
            }
            *cache = None;
            let key = if let Some(refresh) = self.gcp_auth_refresh.as_deref() {
                if rejected.is_some() {
                    self.refresh_gcp_and_execute(refresh).await?
                } else {
                    match self.execute().await {
                        Ok(key) => key,
                        Err(_) => self.refresh_gcp_and_execute(refresh).await?,
                    }
                }
            } else {
                self.execute().await?
            };
            let token = key.token.clone();
            *cache = Some(CachedKey {
                key,
                created: Instant::now(),
            });
            Ok(token)
        })
    }
}

pub(crate) async fn read_output(
    mut command: tokio::process::Command,
    error: fn(&str) -> ModelError,
) -> Result<String, ModelError> {
    let mut child = command
        .spawn()
        .map_err(|_| error("cannot start the command"))?;
    let mut output = Vec::new();
    child
        .stdout
        .take()
        .expect("piped helper output")
        .take(MAX_OUTPUT + 1)
        .read_to_end(&mut output)
        .await
        .map_err(|_| error("cannot read the command output"))?;
    if output.len() as u64 > MAX_OUTPUT {
        return Err(error("command output exceeded the size limit"));
    }
    let status = child
        .wait()
        .await
        .map_err(|_| error("cannot wait for the command"))?;
    if !status.success() {
        return Err(error(&format!("command exited with {status}")));
    }
    String::from_utf8(output).map_err(|_| error("command output must be UTF-8"))
}

pub(crate) fn auth_output() -> Stdio {
    let stderr = io::stderr();
    if stderr.is_terminal()
        && let Ok(terminal) = stderr.as_fd().try_clone_to_owned()
    {
        return Stdio::from(terminal);
    }
    Stdio::null()
}

fn helper_error(detail: &str) -> ModelError {
    ModelError::Protocol(format!("apiKeyHelper: {detail}"))
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn jwt_expiration(token: &str) -> Option<u64> {
    let (_, encoded) = token.split_once('.')?;
    let (payload, signature) = encoded.split_once('.')?;
    if signature.contains('.') {
        return None;
    }
    let mut bytes = Vec::with_capacity(payload.len() * 3 / 4);
    let (mut buffer, mut bits) = (0_u32, 0);
    for byte in payload.bytes() {
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        buffer = buffer << 6 | u32::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
        }
    }
    serde_json::from_slice::<Value>(&bytes).ok()?["exp"].as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn concurrent_requests_share_a_cached_key_and_refresh_after_rejection_or_expiry() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let helper = ApiKeyHelper::new(
            "printf x >> helper-runs; printf fixture-token".into(),
            workspace.path(),
            DEFAULT_TTL_MS,
        );
        let first = helper.key(None).await.unwrap();
        let cached = helper.key(None).await.unwrap();
        assert!(Arc::ptr_eq(&first, &cached));

        let (first_retry, second_retry) = tokio::join!(
            helper.key(Some(first.clone())),
            helper.key(Some(first.clone())),
        );
        let refreshed = first_retry.unwrap();
        assert!(!Arc::ptr_eq(&first, &refreshed));
        assert!(Arc::ptr_eq(&refreshed, &second_retry.unwrap()));

        helper.cache.lock().await.as_mut().unwrap().key.expires_at = Some(unix_seconds());
        let after_jwt_expiry = helper.key(None).await.unwrap();
        assert!(!Arc::ptr_eq(&refreshed, &after_jwt_expiry));

        helper.cache.lock().await.as_mut().unwrap().created -= Duration::from_secs(301);
        let after_ttl = helper.key(None).await.unwrap();
        assert!(!Arc::ptr_eq(&after_jwt_expiry, &after_ttl));
        assert_eq!(
            std::fs::read(workspace.path().join("helper-runs")).unwrap(),
            b"xxxx"
        );
    }

    #[test]
    fn configured_gcp_refresh_round_trips_alongside_the_lookup_command() {
        let helper = ApiKeyHelper::new("lookup".into(), Path::new("/"), DEFAULT_TTL_MS)
            .with_gcp_auth_refresh(Some("refresh".into()));
        let decoded = ApiKeyHelper::decode(&helper.encode()).unwrap().unwrap();
        assert_eq!(decoded.encode(), helper.encode());
    }

    #[test]
    fn console_helper_preserves_both_profile_forms_in_worker_frames() {
        for profile in [None, Some("work-profile".to_owned())] {
            let helper =
                ApiKeyHelper::console_bearer(Path::new("/profile-fixture"), profile.clone());
            let frame = helper.encode();
            assert_eq!(
                frame.get("profile").and_then(Value::as_str),
                profile.as_deref()
            );
            let decoded = ApiKeyHelper::decode(&frame).unwrap().unwrap();
            assert_eq!(decoded.encode(), frame);
            assert!(!decoded.sends_api_key());
            assert_eq!(
                decoded.profile_status_field(),
                Some(crate::console_login::status_field(profile.as_deref()))
            );
        }
    }

    #[tokio::test]
    async fn gcp_refresh_recovers_a_failed_lookup_and_coalesces_rejected_requests() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let helper = ApiKeyHelper::new(
            "test -f refresh-log && printf fixture- && cat refresh-log".into(),
            workspace.path(),
            DEFAULT_TTL_MS,
        )
        .with_gcp_auth_refresh(Some("printf x >> refresh-log".into()));
        let first = helper.key(None).await.unwrap();
        assert_eq!(&*first, "fixture-x");
        let (renewed, concurrent) = tokio::join!(
            helper.key(Some(first.clone())),
            helper.key(Some(first.clone())),
        );
        let renewed = renewed.unwrap();
        assert_eq!(&*renewed, "fixture-xx");
        assert!(Arc::ptr_eq(&renewed, &concurrent.unwrap()));
        assert!(Arc::ptr_eq(&renewed, &helper.key(None).await.unwrap()));
        assert_eq!(
            std::fs::read(workspace.path().join("refresh-log")).unwrap(),
            b"xx"
        );
    }

    #[test]
    fn jwt_expiry_uses_the_payload_and_ignores_opaque_keys() {
        assert_eq!(
            jwt_expiration("e30.eyJleHAiOjIwMDAwMDAwMDB9.fixture"),
            Some(2_000_000_000)
        );
        assert_eq!(jwt_expiration("opaque"), None);
        assert_eq!(jwt_expiration("fixture.bad*.fixture"), None);
        assert_eq!(jwt_expiration("e30.e30.fixture"), None);
    }
}
