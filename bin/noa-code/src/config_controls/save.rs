use std::io;

use noa_code_noa::TerminalTab;

use super::{
    Controls, Setting,
    choices::{
        CROSS_SESSION_INBOUND_LABEL, DIALOG_EXPIRY_LABEL, DIFF_TOOL_LABEL, EDITOR_MODE_CHOICES,
        EDITOR_MODE_LABEL, NOTIFICATION_CHOICES, QUESTION_TIMEOUT_LABEL, TIME_FORMAT_LABEL,
    },
};
use crate::{
    peer_messaging::Inbound,
    settings::{self, DiffTool, Settings, TimeoutPreset},
    tui,
    tui::notification_channel::NotificationChannel,
    wall_clock::TimeFormat,
};

fn cannot_save(error: &io::Error) -> String {
    format!(
        "Cannot save settings: {}",
        tui::safe_text(&error.to_string())
    )
}

impl Controls<'_> {
    pub(super) fn save_question_timeout(&self, timeout: TimeoutPreset) -> String {
        if let Some(reason) = self.notification_lock(self.settings.question_timeout().1) {
            return reason.into();
        }
        let user = self.user.expect("available personal settings");
        match self.settings.save_question_timeout(user, timeout) {
            Ok(()) => format!("Set {QUESTION_TIMEOUT_LABEL} to {}", timeout.value()),
            Err(error) => cannot_save(&error),
        }
    }

    pub(super) fn save_dialog_expiry(&self, expiry: TimeoutPreset) -> String {
        if let Some(reason) = self.notification_lock(self.settings.dialog_expiry().1) {
            return reason.into();
        }
        let user = self.user.expect("available personal settings");
        match self.settings.save_dialog_expiry(user, expiry) {
            Ok(()) => format!("Set {DIALOG_EXPIRY_LABEL} to {}", expiry.value()),
            Err(error) => cannot_save(&error),
        }
    }

    pub(super) fn save_cross_session_inbound(&self, mode: Inbound) -> String {
        if let Some(reason) = self.notification_lock(self.settings.cross_session_inbound().1) {
            return reason.into();
        }
        let user = self.user.expect("available personal settings");
        match self.settings.save_cross_session_inbound(user, mode) {
            Ok(()) => format!("Set {CROSS_SESSION_INBOUND_LABEL} to {}", mode.label()),
            Err(error) => cannot_save(&error),
        }
    }

    pub(super) fn save_editor_mode(&self, vim: bool) -> String {
        if let Some(reason) = self.notification_lock(self.settings.vim_preference().1) {
            return reason.into();
        }
        let user = self.user.expect("available personal settings");
        match self.settings.save_vim_preference(user, vim) {
            Ok(()) => format!(
                "Set {EDITOR_MODE_LABEL} to {}",
                EDITOR_MODE_CHOICES[usize::from(vim)].0
            ),
            Err(error) => cannot_save(&error),
        }
    }

    pub(super) fn save_diff_tool(&self, tool: DiffTool) -> String {
        if let Some(reason) = self.notification_lock(self.settings.diff_tool().1) {
            return reason.into();
        }
        let user = self.user.expect("available personal settings");
        match self.settings.save_diff_tool(user, tool) {
            Ok(()) => format!("Set {DIFF_TOOL_LABEL} to {}", tool.value()),
            Err(error) => cannot_save(&error),
        }
    }

    pub(super) fn save_time_format(&self, format: TimeFormat) -> String {
        if let Some(reason) = self.notification_lock(self.settings.time_format_preference().1) {
            return reason.into();
        }
        let user = self.user.expect("available personal settings");
        let value = format.value().to_owned();
        match self.settings.save_time_format(user, format) {
            Ok(()) => format!("Set {TIME_FORMAT_LABEL} to {value}"),
            Err(error) => cannot_save(&error),
        }
    }

    pub(super) async fn save_notification(&self, value: &str) -> String {
        let Some((key, label)) = NOTIFICATION_CHOICES
            .into_iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(value))
        else {
            return format!(
                "Unknown notification channel {:?}. Run /config to see the available channels.",
                tui::safe_text(value)
            );
        };
        let (_, overridden) = self.settings.notification_preference();
        if let Some(reason) = self.notification_lock(overridden) {
            return reason.to_owned();
        }
        let user = self.user.expect("personal settings directory");
        match self.settings.save_notification_preference(user, key) {
            Ok(()) => {
                if let Some(notifications) = self.notifications {
                    notifications.set_channel(NotificationChannel::from_preference(key).await);
                }
                format!("Set Local notifications to {label}")
            }
            Err(error) => format!(
                "Cannot save Local notifications: {}",
                tui::safe_text(&error.to_string())
            ),
        }
    }

    pub(super) fn save(&mut self, setting: Setting, enabled: bool) -> String {
        if matches!(
            setting,
            Setting::TerminalProgress
                | Setting::SessionRecap
                | Setting::PromptSuggestions
                | Setting::AutoScroll
                | Setting::ReduceMotion
                | Setting::ShowTips
                | Setting::RespectGitignore
                | Setting::ShowTurnDuration
                | Setting::ShowPrStatusFooter
        ) && let Some(reason) = self.fixed(setting, None)
        {
            return reason.into();
        }
        let Some(user) = self.user else {
            return "Personal settings are unavailable in this session.".into();
        };
        let saved = match setting {
            Setting::Checkpoints => Settings::save_file_checkpointing(user, enabled).map(|()| {
                if self.use_personal && !self.settings.file_checkpointing().1 {
                    self.checkpoints_enabled = enabled && self.store.is_some();
                }
            }),
            Setting::AutoCompact => {
                self.settings
                    .save_auto_compaction(user, enabled, self.use_personal)
            }
            Setting::Thinking => self
                .settings
                .save_thinking(user, enabled, self.use_personal),
            Setting::IdleCompaction => {
                self.settings
                    .save_idle_compaction(user, enabled, self.use_personal)
            }
            Setting::PlanAutoMode => {
                self.settings
                    .save_plan_auto_mode(user, enabled, self.use_personal)
            }
            Setting::DefaultAgentsView => settings::save_default_to_agents_view(
                self.global_agents_config
                    .as_deref()
                    .expect("global agent view configuration"),
                enabled,
            ),
            Setting::TerminalProgress => {
                self.settings
                    .save_terminal_progress(user, enabled)
                    .map(|()| {
                        TerminalTab::set_progress_enabled(
                            self.settings.terminal_progress_preference().0,
                        );
                    })
            }
            Setting::SessionRecap => self.settings.save_away_summary(user, enabled),
            Setting::PromptSuggestions => self.settings.save_prompt_suggestion(user, enabled),
            Setting::Verbose => self.settings.save_verbose(user, enabled, self.use_personal),
            Setting::AutoScroll => self.settings.save_auto_scroll(user, enabled),
            Setting::CopyOnSelect => self.settings.save_copy_on_select(enabled),
            Setting::ExternalEditorContext => self.settings.save_external_editor_context(enabled),
            Setting::ReduceMotion => {
                self.settings
                    .save_reduced_motion(user, enabled, self.use_personal)
            }
            Setting::ShowTips => self.settings.save_show_tips(user, enabled),
            Setting::RespectGitignore => self.settings.save_respect_gitignore(enabled),
            Setting::ShowTurnDuration => self.settings.save_show_turn_duration(user, enabled),
            Setting::ShowPrStatusFooter => self.settings.save_pr_status_footer(enabled),
            Setting::CopyFullResponse => self.settings.save_copy_full_response(enabled),
        };
        match saved {
            Ok(()) => format!("Set {} to {enabled}", setting.label()),
            Err(error) => format!(
                "Cannot save {}: {}",
                setting.label(),
                tui::safe_text(&error.to_string())
            ),
        }
    }
}
