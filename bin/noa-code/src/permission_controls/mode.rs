use std::io;

use noa_code_agent::{SessionConfig, SessionJournal};
use noa_code_tools::{ClaudePermissionMode, PermissionMode};

use super::{Controls, MODES};

impl Controls {
    pub fn restore_session(
        &self,
        mode: Option<ClaudePermissionMode>,
        plan_text: Option<&str>,
    ) -> io::Result<()> {
        if let Some(mode) = mode {
            self.validate(mode).map_err(io::Error::other)?;
        }
        self.restore_plan(mode == Some(ClaudePermissionMode::Plan), plan_text)?;
        self.rules.set_mode(mode).map_err(io::Error::other)?;
        self.update_prompt();
        Ok(())
    }

    pub(crate) fn needs_auto_classifier(&self, can_change_mode: bool) -> bool {
        self.validate(ClaudePermissionMode::Auto).is_ok()
            && (self.active_mode() == Some(ClaudePermissionMode::Auto)
                || can_change_mode
                || self.can_review_plan()
                || self.planning() && self.rules.reviews_plan_shell())
    }

    pub fn session_name(&self) -> &'static str {
        if self.base == PermissionMode::ReadOnly {
            self.initial_name
        } else {
            self.rules
                .recorded_mode()
                .map_or(self.initial_name, ClaudePermissionMode::name)
        }
    }

    pub(super) fn validate(&self, mode: ClaudePermissionMode) -> Result<(), &'static str> {
        if self.base == PermissionMode::ReadOnly && mode != ClaudePermissionMode::Plan {
            return Err("The workspace was opened with read-only permissions.");
        }
        self.rules.validate_mode(mode)?;
        if mode == ClaudePermissionMode::BypassPermissions && !self.bypass_available {
            return Err("bypassPermissions requires opting in at launch.");
        }
        Ok(())
    }

    pub fn set(&self, mode: ClaudePermissionMode) -> Result<&'static str, &'static str> {
        let was_planning = self.planning();
        self.prepare_mode(mode, was_planning)?;
        self.rules.set_mode(Some(mode))?;
        self.update_prompt();
        self.note_model_switch(was_planning);
        Ok(mode.name())
    }

    pub(super) fn note_model_switch(&self, was_planning: bool) {
        if let Some((hooks, settings)) = self.model_switch.as_deref() {
            hooks.planning_changed(settings, was_planning);
        }
    }

    pub(super) fn prepare_mode(
        &self,
        mode: ClaudePermissionMode,
        was_planning: bool,
    ) -> Result<(), &'static str> {
        self.validate(mode)?;
        if mode == ClaudePermissionMode::Plan
            && !was_planning
            && let Some(plan) = &self.plan
        {
            if self.editable_plan {
                if let Err(error) = plan.start(None) {
                    eprintln!("Cannot prepare a plan draft: {error}");
                    return Err("Plan mode was not entered.");
                }
            } else {
                plan.end();
            }
        }
        Ok(())
    }

    pub fn cycle(&self) -> Result<&'static str, &'static str> {
        let current = self.rules.active_mode();
        let start = MODES
            .iter()
            .position(|mode| Some(*mode) == current)
            .unwrap_or(0);
        let modes = MODES.iter().cycle().skip(start + 1).take(MODES.len());
        let next = modes
            .copied()
            .filter(|mode| *mode != ClaudePermissionMode::DontAsk)
            .filter(|mode| Some(*mode) != current)
            .find(|mode| self.validate(*mode).is_ok())
            .ok_or("No other permission mode is available.")?;
        self.set(next)
    }

    pub fn record(
        &self,
        config: &mut SessionConfig,
        journal: &mut SessionJournal,
    ) -> io::Result<()> {
        let name = self.session_name();
        if name != journal.permission_mode().unwrap_or(&config.permissions) {
            journal.select_permission_mode(name)?;
        }
        if name != config.permissions {
            config.permissions = name.into();
        }
        Ok(())
    }
}

pub fn display_mode_change(result: Result<&str, &str>) {
    let display = match result {
        Ok(mode) => format!("Permission mode  {mode}"),
        Err(error) => error.to_owned(),
    };
    let newline = if crossterm::terminal::is_raw_mode_enabled().unwrap_or(false) {
        "\r\n"
    } else {
        "\n"
    };
    print!("{display}{newline}");
}
