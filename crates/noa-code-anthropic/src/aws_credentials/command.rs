use std::process::Stdio;
use std::time::Duration;

use noa_code_core::ModelError;
use serde_json::Value;
use tokio::io::AsyncReadExt;

use super::timestamp::parse_timestamp;
use super::{AwsCredentialProvider, AwsCredentials};

const COMMAND_ENVIRONMENT: [&str; 5] = [
    "AWS_PROFILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
    "AWS_REGION",
    "AWS_DEFAULT_REGION",
];
const WITHHELD_FROM_COMMANDS: [&str; 9] = [
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
    "AWS_BEARER_TOKEN_BEDROCK",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_IDENTITY_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
    "OPENAI_API_KEY",
];

const REFRESH_TIMEOUT: Duration = Duration::from_secs(180);

const OUTPUT_LIMIT: u64 = 65_536;

impl AwsCredentialProvider {
    fn command(&self, command: &str) -> tokio::process::Command {
        let mut process = tokio::process::Command::new("/bin/sh");
        process
            .args(["-c", command])
            .process_group(0)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        if !self.config.cwd.as_os_str().is_empty() {
            process.current_dir(&self.config.cwd);
        }
        for key in WITHHELD_FROM_COMMANDS {
            process.env_remove(key);
        }
        for key in COMMAND_ENVIRONMENT {
            if let Some(value) = self.var(key) {
                process.env(key, value);
            }
        }
        process
    }

    pub(super) async fn export(
        &self,
        command: &str,
        limit: Option<Duration>,
    ) -> Result<AwsCredentials, ModelError> {
        let read = self.command_credentials(command, "awsCredentialExport");
        match limit {
            Some(limit) => tokio::time::timeout(limit, read).await.map_err(|_| {
                ModelError::Protocol("awsCredentialExport: command timed out".into())
            })?,
            None => read.await,
        }
    }

    pub(super) async fn command_credentials(
        &self,
        command: &str,
        label: &str,
    ) -> Result<AwsCredentials, ModelError> {
        let error = |detail: &str| ModelError::Protocol(format!("{label}: {detail}"));
        let mut child = self
            .command(command)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| error("cannot start the command"))?;
        let mut output = Vec::new();
        child
            .stdout
            .take()
            .expect("piped credential command output")
            .take(OUTPUT_LIMIT + 1)
            .read_to_end(&mut output)
            .await
            .map_err(|_| error("cannot read the command output"))?;
        if output.len() as u64 > OUTPUT_LIMIT {
            return Err(error("command output exceeded the size limit"));
        }
        let status = child
            .wait()
            .await
            .map_err(|_| error("cannot wait for the command"))?;
        if !status.success() {
            return Err(error(&format!("command exited with {status}")));
        }
        let text = String::from_utf8(output).map_err(|_| error("command output must be UTF-8"))?;
        parse_credentials(&text).ok_or_else(|| {
            error("command output must be JSON with AccessKeyId and SecretAccessKey")
        })
    }

    pub(super) async fn run_refresh(&self, command: &str) -> Result<(), ModelError> {
        let error = |detail: &str| ModelError::Protocol(format!("awsAuthRefresh: {detail}"));
        let mut child = self
            .command(command)
            .stdout((self.refresh_output)())
            .stderr((self.refresh_output)())
            .spawn()
            .map_err(|_| error("cannot start the command"))?;
        let status = tokio::time::timeout(REFRESH_TIMEOUT, child.wait())
            .await
            .map_err(|_| error("command timed out"))?
            .map_err(|_| error("cannot wait for the command"))?;
        if status.success() {
            Ok(())
        } else {
            Err(error(&format!("command exited with {status}")))
        }
    }
}

fn parse_credentials(text: &str) -> Option<AwsCredentials> {
    let value: Value = serde_json::from_str(text.trim()).ok()?;
    let fields = value
        .get("Credentials")
        .filter(|nested| nested.is_object())
        .unwrap_or(&value);
    let field = |name: &str| {
        fields[name]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    Some(AwsCredentials {
        access_key_id: field("AccessKeyId")?,
        secret_access_key: field("SecretAccessKey")?,
        session_token: field("SessionToken"),
        expiration: field("Expiration").as_deref().and_then(parse_timestamp),
    })
}
