use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

use noa_code_core::Message;
use noa_code_tools::ClaudePermissionMode;
use serde_json::Value;

use super::Controls;
use super::dialog::select_item;
use crate::tui;

impl Controls {
    pub(crate) async fn setup_auto_mode(
        &self,
        cwd: &Path,
        messages: &[Message],
        provider: (
            crate::providers::Backend,
            Option<&str>,
            Option<&crate::providers::Api>,
        ),
        rich: bool,
    ) {
        use crate::auto_permission::{policy_client, setup};
        let Some(auto) = self
            .auto_mode
            .as_deref()
            .filter(|auto| auto.settings.auto_mode_setup_enabled())
        else {
            println!("Unknown command: {}", setup::NAME);
            return;
        };
        let Some(user) = auto.user.as_deref().filter(|_| io::stdin().is_terminal()) else {
            println!("{}", setup::HEADLESS);
            return;
        };
        if let Err(error) = self.validate(ClaudePermissionMode::Auto) {
            println!("{error}");
            return;
        }
        if let Err(error) = setup::run(&auto.settings, user, cwd, messages, rich, |settings| {
            policy_client(settings, provider.0, provider.1, provider.2)
        })
        .await
        {
            eprintln!("{}", tui::safe_text(&error));
        }
    }

    pub(crate) fn offer_auto_mode_setup(&self, rich: bool) -> io::Result<bool> {
        if self.active_mode() != Some(ClaudePermissionMode::Auto) || !io::stdin().is_terminal() {
            return Ok(false);
        }
        let Some(auto) = &self.auto_mode else {
            return Ok(false);
        };
        let Some(user) = auto.user.as_deref() else {
            return Ok(false);
        };
        if !auto.settings.auto_mode_setup_offer_enabled() {
            return Ok(false);
        }
        let offered = auto
            .settings
            .directories
            .current_session_id()
            .is_some_and(|session| {
                auto.for_session(&session, |denials| denials.take_setup_offer(&session))
                    .unwrap_or_default()
            });
        if !offered {
            return Ok(false);
        }
        match select_item(
            "Teach auto mode about your environment?",
            &["Set up now", "Maybe later", "Don't show again"],
            rich,
        )? {
            Some(0) => Ok(true),
            Some(2) => {
                auto.settings.dismiss_auto_mode_setup_offer(user)?;
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    pub(crate) fn auto_default_path(&self) -> Option<PathBuf> {
        let auto = self.auto_mode.as_ref()?;
        auto.user.as_ref()?;
        if auto.settings.has_managed_permission_default()
            || self.validate(ClaudePermissionMode::Auto).is_err()
        {
            return None;
        }
        self.files.user_path().ok()
    }

    pub(crate) fn personal_default_mode(&self, path: &Path) -> io::Result<Option<Value>> {
        self.files.user_default_mode(path)
    }

    pub(crate) fn save_auto_default(
        &self,
        path: &Path,
        reviewed: Option<&Value>,
    ) -> io::Result<()> {
        if self.auto_default_path().as_deref() != Some(path) {
            return Err(io::Error::other(
                "Auto mode is unavailable as a personal default.",
            ));
        }
        self.files
            .save_user_default_mode(path, ClaudePermissionMode::Auto, reviewed)
    }
}
