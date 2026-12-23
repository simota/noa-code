use std::path::PathBuf;

use noa_code_core::ModelError;

use super::ini::ini_section;
use super::{AwsCredentialProvider, AwsCredentials};

impl AwsCredentialProvider {
    pub(super) async fn chain(&self) -> Result<AwsCredentials, ModelError> {
        if let (Some(access_key_id), Some(secret_access_key)) = (
            self.var("AWS_ACCESS_KEY_ID"),
            self.var("AWS_SECRET_ACCESS_KEY"),
        ) {
            return Ok(AwsCredentials {
                access_key_id: access_key_id.to_owned(),
                secret_access_key: secret_access_key.to_owned(),
                session_token: self.var("AWS_SESSION_TOKEN").map(str::to_owned),
                expiration: None,
            });
        }
        let profile = self.var("AWS_PROFILE").unwrap_or("default").to_owned();
        let config = self
            .aws_file("AWS_CONFIG_FILE", "config")
            .unwrap_or_default();
        let mut values = if profile == "default" {
            ini_section(&config, "default").or_else(|| ini_section(&config, "profile default"))
        } else {
            ini_section(&config, &format!("profile {profile}"))
        }
        .unwrap_or_default();
        if let Some(credentials) = self.aws_file("AWS_SHARED_CREDENTIALS_FILE", "credentials")
            && let Some(section) = ini_section(&credentials, &profile)
        {
            values.extend(section);
        }
        if let (Some(access_key_id), Some(secret_access_key)) = (
            values.get("aws_access_key_id"),
            values.get("aws_secret_access_key"),
        ) {
            return Ok(AwsCredentials {
                access_key_id: access_key_id.clone(),
                secret_access_key: secret_access_key.clone(),
                session_token: values.get("aws_session_token").cloned(),
                expiration: None,
            });
        }
        if let Some(command) = values.get("credential_process") {
            return self
                .command_credentials(command, "credential_process")
                .await;
        }
        if values.contains_key("sso_account_id") {
            return self.sso_credentials(&values, &config).await;
        }
        Err(ModelError::Protocol(format!(
            "No AWS credentials found for Amazon Bedrock: set AWS_BEARER_TOKEN_BEDROCK, \
             set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY, or configure the AWS profile {profile}"
        )))
    }

    pub(super) fn home(&self) -> Option<PathBuf> {
        self.var("HOME")
            .map(PathBuf::from)
            .or_else(std::env::home_dir)
    }

    fn aws_file(&self, variable: &str, default_name: &str) -> Option<String> {
        let path = match self.var(variable) {
            Some(path) => match path.strip_prefix("~/") {
                Some(relative) => self.home()?.join(relative),
                None => PathBuf::from(path),
            },
            None => self.home()?.join(".aws").join(default_name),
        };
        std::fs::read_to_string(path).ok()
    }
}
