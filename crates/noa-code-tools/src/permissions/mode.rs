use std::future::Future;
use std::str::FromStr;
use std::sync::Arc;

use super::{PermissionRules, TEAMMATE_PERMISSIONS, TeammatePermissionContext};
use crate::PermissionMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudePermissionMode {
    Manual,
    AcceptEdits,
    Plan,
    Auto,
    DontAsk,
    BypassPermissions,
}

impl ClaudePermissionMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Manual => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::Auto => "auto",
            Self::DontAsk => "dontAsk",
            Self::BypassPermissions => "bypassPermissions",
        }
    }

    pub fn sandbox_mode(self) -> PermissionMode {
        match self {
            Self::Plan => PermissionMode::ReadOnly,
            Self::BypassPermissions => PermissionMode::Full,
            _ => PermissionMode::WorkspaceWrite,
        }
    }
}

impl FromStr for ClaudePermissionMode {
    type Err = &'static str;

    fn from_str(mode: &str) -> Result<Self, Self::Err> {
        match mode {
            "default" | "manual" => Ok(Self::Manual),
            "acceptEdits" => Ok(Self::AcceptEdits),
            "plan" => Ok(Self::Plan),
            "auto" => Ok(Self::Auto),
            "dontAsk" => Ok(Self::DontAsk),
            "bypassPermissions" => Ok(Self::BypassPermissions),
            _ => Err(
                "expected default, manual, acceptEdits, plan, auto, dontAsk or bypassPermissions",
            ),
        }
    }
}

impl PermissionRules {
    pub const RESTRICTED_BYPASS_ERROR: &str = "bypassPermissions not supported in restricted mode";

    pub fn configured_mode(&self) -> Option<ClaudePermissionMode> {
        self.active_mode().map(|mode| {
            if self.validate_mode(mode).is_ok() {
                mode
            } else {
                ClaudePermissionMode::Manual
            }
        })
    }

    pub fn set_mode(&self, mode: Option<ClaudePermissionMode>) -> Result<(), &'static str> {
        if let Some(mode) = mode {
            self.validate_mode(mode)?;
        }
        let mut session = self.session.write().expect("session permissions");
        *self.mode.write().expect("permission mode") = mode;
        session.mode = None;
        Ok(())
    }

    pub fn active_mode(&self) -> Option<ClaudePermissionMode> {
        let lead = self
            .session
            .read()
            .expect("session permissions")
            .mode
            .or_else(|| self.recorded_mode());
        TEAMMATE_PERMISSIONS
            .try_with(|context| {
                if Arc::ptr_eq(&context.origin, &self.mode) {
                    (context.mode)(lead)
                } else {
                    lead
                }
            })
            .unwrap_or(lead)
    }

    pub async fn with_teammate_mode<T>(
        &self,
        mode: impl Fn(Option<ClaudePermissionMode>) -> Option<ClaudePermissionMode>
        + Send
        + Sync
        + 'static,
        turn: impl Future<Output = T>,
    ) -> T {
        self.with_teammate_permissions(false, mode, turn).await
    }

    pub async fn with_teammate_permissions<T>(
        &self,
        split_pane: bool,
        mode: impl Fn(Option<ClaudePermissionMode>) -> Option<ClaudePermissionMode>
        + Send
        + Sync
        + 'static,
        turn: impl Future<Output = T>,
    ) -> T {
        TEAMMATE_PERMISSIONS
            .scope(
                TeammatePermissionContext {
                    origin: self.mode.clone(),
                    mode: Box::new(mode),
                    split_pane,
                },
                turn,
            )
            .await
    }

    pub fn recorded_mode(&self) -> Option<ClaudePermissionMode> {
        *self.mode.read().expect("permission mode")
    }

    pub fn planning(&self) -> bool {
        self.active_mode() == Some(ClaudePermissionMode::Plan)
    }

    pub fn validate_mode(&self, mode: ClaudePermissionMode) -> Result<(), &'static str> {
        match mode {
            ClaudePermissionMode::Auto if self.disable_auto => {
                Err("auto is disabled by Claude Code settings")
            }
            ClaudePermissionMode::BypassPermissions if self.restricted_file_root.is_some() => {
                Err(Self::RESTRICTED_BYPASS_ERROR)
            }
            ClaudePermissionMode::BypassPermissions if self.disable_bypass => {
                Err("bypassPermissions is disabled by Claude Code settings")
            }
            _ => Ok(()),
        }
    }
}
