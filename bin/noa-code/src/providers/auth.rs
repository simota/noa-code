use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use serde_json::{Value, json};

use super::{
    ANTHROPIC_API_KEY, ANTHROPIC_AUTH_TOKEN, ANTHROPIC_BASE_URL, Backend, CloudProvider,
    anthropic_gateway_base, anthropic_gateway_key, cloud_gateway, profile_for_destination,
};
use crate::managed_sessions::Store;
use crate::settings::Settings;

#[derive(clap::Subcommand)]
pub(crate) enum Command {
    /// Sign in to Claude Console using the ant CLI
    Login {
        /// Use a Claude Console account
        #[arg(long)]
        console: bool,
        /// Complete console sign-in without opening a local browser
        #[arg(long)]
        no_browser: bool,
        /// Select a Claude Console workspace
        #[arg(long)]
        workspace_id: Option<String>,
    },
    /// Sign out of the noa-code Claude Console profile
    Logout,
    /// Show authentication status
    Status {
        /// Output JSON (default)
        #[arg(long)]
        json: bool,
        /// Output plain text
        #[arg(long)]
        text: bool,
    },
}

impl Command {
    pub(crate) fn run(
        self,
        backend: Backend,
        config_directory: Option<&Path>,
        load_settings: impl FnOnce() -> io::Result<Settings>,
    ) -> io::Result<ExitCode> {
        let text = match self {
            Self::Login {
                no_browser,
                workspace_id,
                console: _,
            } => {
                crate::console_login::login(no_browser, workspace_id.as_deref())?;
                return Ok(ExitCode::SUCCESS);
            }
            Self::Logout => {
                crate::console_login::logout()?;
                return Ok(ExitCode::SUCCESS);
            }
            Self::Status { text, json: _ } => text,
        };
        let status = Status::read(backend, &load_settings()?);
        let mut output = io::stdout().lock();
        if text {
            status.write_text(&mut output)?;
        } else {
            let sessions = Store::from_environment().ok();
            let document = status.json(config_directory, sessions.as_ref().map(Store::directory));
            serde_json::to_writer_pretty(&mut output, &document)?;
            writeln!(output)?;
        }
        output.flush()?;
        Ok(if status.logged_in() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
}

struct Status {
    provider: &'static str,
    method: &'static str,
    api_key_source: Option<&'static str>,
    fields: Vec<(&'static str, String)>,
}

impl Status {
    fn read(backend: Backend, settings: &Settings) -> Self {
        if backend == Backend::Openai {
            let has_key = crate::credentials::api_key("OPENAI_API_KEY").is_ok();
            return Self {
                provider: "openai",
                method: if has_key { "api_key" } else { "none" },
                api_key_source: has_key.then_some("OPENAI_API_KEY"),
                fields: vec![("API provider", "OpenAI".into())],
            };
        }
        let config = settings.active_gateway_settings();
        if let Some(provider) = CloudProvider::selected(|name| cloud_gateway::value(&config, name))
        {
            return Self {
                provider: provider.auth_id(),
                method: "third_party",
                api_key_source: None,
                fields: provider.authentication_fields(&config),
            };
        }
        let has_helper = settings.api_key_helper().is_some();
        let has_key = anthropic_gateway_key(&config, has_helper, settings.bare()).is_ok();
        let has_bearer = cloud_gateway::value(&config, ANTHROPIC_AUTH_TOKEN)
            .is_some_and(|token| !token.trim().is_empty());
        let base = anthropic_gateway_base(&config);
        let can_use_profile = !has_key
            && !has_bearer
            && !has_helper
            && noa_code_anthropic::gateway_headers_authenticate(
                &cloud_gateway::custom_headers(&config, None, &base),
                "",
            )
            .is_ok_and(|authenticates| !authenticates);
        let profile = if can_use_profile {
            profile_for_destination(&base, settings.bare())
                .ok()
                .flatten()
        } else {
            None
        };
        let mut fields = Vec::new();
        if has_bearer {
            fields.push(("Auth token", ANTHROPIC_AUTH_TOKEN.into()));
        } else if has_helper && !has_key {
            fields.push(("Auth token", "apiKeyHelper".into()));
        } else if let Some(profile) = &profile {
            fields.push(profile.status_field());
        }
        if has_key {
            fields.push(("API key", ANTHROPIC_API_KEY.into()));
        }
        if cloud_gateway::value(&config, ANTHROPIC_BASE_URL).is_some()
            && let Some(endpoint) = cloud_gateway::display_endpoint(&base)
        {
            fields.push(("Anthropic base URL", endpoint));
        }
        Self {
            provider: "firstParty",
            method: match (has_bearer || profile.is_some(), has_key, has_helper) {
                (true, _, _) => "oauth_token",
                (_, true, _) => "api_key",
                (_, _, true) => "api_key_helper",
                _ => "none",
            },
            api_key_source: if has_key {
                Some(ANTHROPIC_API_KEY)
            } else if has_helper {
                Some("apiKeyHelper")
            } else {
                None
            },
            fields,
        }
    }

    fn logged_in(&self) -> bool {
        self.method != "none"
    }

    fn json(&self, config_directory: Option<&Path>, sessions_directory: Option<&Path>) -> Value {
        let mut document = json!({
            "loggedIn": self.logged_in(),
            "authMethod": self.method,
            "apiProvider": self.provider,
            "analyticsDisabled": true,
            "projectsDirectory": sessions_directory.map(Path::to_string_lossy),
            "configDirectory": config_directory.map(Path::to_string_lossy),
            "loginExpiresAt": null,
        });
        if let Some(source) = self.api_key_source {
            document["apiKeySource"] = json!(source);
        }
        document
    }

    fn write_text(&self, output: &mut impl Write) -> io::Result<()> {
        for (label, value) in &self.fields {
            if value.is_empty() {
                writeln!(output, "{label}")?;
            } else {
                writeln!(output, "{label}: {}", crate::tui::safe_text(value))?;
            }
        }
        if !self.logged_in() {
            writeln!(output, "No authentication configured.")?;
        }
        Ok(())
    }
}
