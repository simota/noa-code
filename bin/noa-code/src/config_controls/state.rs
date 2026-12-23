use super::{Controls, Setting};
use crate::settings;

impl Controls<'_> {
    pub(super) fn enabled(&self, setting: Setting) -> bool {
        match setting {
            Setting::Checkpoints => self.checkpoints_enabled,
            Setting::AutoCompact => self.auto_compaction_enabled(),
            Setting::Thinking => self.settings.thinking_preference().0,
            Setting::IdleCompaction => {
                !self.settings.compaction_disabled() && self.settings.idle_compaction_preference().0
            }
            Setting::PlanAutoMode => self.settings.plan_auto_mode_preference().0,
            Setting::DefaultAgentsView => self
                .global_agents_config
                .as_deref()
                .is_some_and(|path| settings::default_to_agents_view(path).unwrap_or(false)),
            Setting::TerminalProgress => self.settings.terminal_progress_preference().0,
            Setting::SessionRecap => self.settings.away_summary_preference().0,
            Setting::PromptSuggestions => self.settings.prompt_suggestion_preference().0,
            Setting::Verbose => self.settings.verbose_output(self.verbose_flag).enabled(),
            Setting::AutoScroll => self.settings.auto_scroll_preference().0,
            Setting::CopyOnSelect => self.settings.copy_on_select(),
            Setting::ExternalEditorContext => self.settings.external_editor_context(),
            Setting::ReduceMotion => self.settings.reduced_motion_preference().0,
            Setting::ShowTips => self.settings.show_tips_preference().0,
            Setting::RespectGitignore => self.settings.respect_gitignore_preference().0,
            Setting::ShowTurnDuration => self.settings.show_turn_duration_preference().0,
            Setting::ShowPrStatusFooter => self
                .settings
                .global_ui_preferences()
                .pr_status_footer_enabled(),
            Setting::CopyFullResponse => self.settings.copy_full_response(),
        }
    }

    pub(super) fn fixed(
        &self,
        setting: Setting,
        thinking_lock: Option<&'static str>,
    ) -> Option<&'static str> {
        if matches!(setting, Setting::AutoCompact | Setting::IdleCompaction)
            && self.settings.compaction_disabled()
        {
            return Some("Disabled by DISABLE_COMPACT.");
        }
        let overridden = match setting {
            Setting::Checkpoints => {
                if self.settings.file_checkpointing_disabled() {
                    return Some("Disabled by CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING.");
                }
                if self.store.is_none() {
                    return Some("File checkpoint storage is unavailable.");
                }
                self.settings.file_checkpointing().1
            }
            Setting::AutoCompact => {
                if self.settings.auto_compaction_disabled() {
                    return Some("Disabled by DISABLE_AUTO_COMPACT.");
                }
                if !self.compaction_allowed {
                    return Some("Disabled for this session.");
                }
                self.settings.auto_compaction_preference().1
            }
            Setting::Thinking => {
                if thinking_lock.is_some() {
                    return thinking_lock;
                }
                self.settings.thinking_preference().1
            }
            Setting::IdleCompaction => self.settings.idle_compaction_preference().1,
            Setting::PlanAutoMode => self.settings.plan_auto_mode_preference().1,
            Setting::DefaultAgentsView
            | Setting::CopyOnSelect
            | Setting::ExternalEditorContext
            | Setting::CopyFullResponse => {
                return None;
            }
            Setting::AutoScroll => self.settings.auto_scroll_preference().1,
            Setting::TerminalProgress => self.settings.terminal_progress_preference().1,
            Setting::ReduceMotion => self.settings.reduced_motion_preference().1,
            Setting::ShowTips => self.settings.show_tips_preference().1,
            Setting::ShowTurnDuration => self.settings.show_turn_duration_preference().1,
            Setting::ShowPrStatusFooter => false,
            Setting::RespectGitignore => {
                if self.settings.respect_gitignore_preference().1 {
                    return Some("Set by the active settings files or launch settings.");
                }
                false
            }
            Setting::Verbose => {
                if self.verbose_flag {
                    return Some("Set by --verbose.");
                }
                self.settings.verbose_output(false).fixed()
            }
            Setting::SessionRecap => {
                if self.settings.away_summary_override().is_some() {
                    return Some("Set by CLAUDE_CODE_ENABLE_AWAY_SUMMARY.");
                }
                self.settings.away_summary_preference().1
            }
            Setting::PromptSuggestions => {
                if self.settings.prompt_suggestion_override().is_some() {
                    return Some("Set by CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION.");
                }
                self.settings.prompt_suggestion_preference().1
            }
        };
        if overridden {
            Some("Set by the active project, local, or launch settings.")
        } else if !self.use_personal {
            Some("Personal settings are excluded from this session.")
        } else if self.user.is_none() {
            Some("Personal settings are unavailable in this session.")
        } else {
            None
        }
    }

    pub(super) fn supports_assignment(&self, setting: Setting) -> bool {
        match setting {
            Setting::Checkpoints => !self.settings.file_checkpointing_disabled(),
            Setting::DefaultAgentsView => self.global_agents_config.is_some(),
            _ => true,
        }
    }

    pub(super) fn notification_lock(&self, overridden: bool) -> Option<&'static str> {
        if overridden {
            Some("Set by a higher-priority settings source.")
        } else if !self.use_personal {
            Some("Personal settings are excluded from this session.")
        } else if self.user.is_none() {
            Some("Personal settings are unavailable in this session.")
        } else {
            None
        }
    }
}
