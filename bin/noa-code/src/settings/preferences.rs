use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::tui;
use crate::wall_clock::TimeFormat;

use super::environment::enabled_switch;
use super::global_config::legacy_global_settings;
use super::local::update_settings_file;
use super::renderer::{FocusView, VerboseOutput};
use super::{
    AWAY_SUMMARY_ENABLED, CROSS_SESSION_INBOUND, DIALOG_EXPIRY, DISABLE_TERMINAL_TITLE,
    EMOJI_COMPLETION_ENABLED, ENABLE_AWAY_SUMMARY, PROMPT_SUGGESTION_ENABLED, QUESTION_TIMEOUT,
    REDUCED_MOTION, SHOW_TIPS, SHOW_TURN_DURATION, SYNTAX_HIGHLIGHTING_DISABLED, Settings,
    TERMINAL_PROGRESS_BAR, TERMINAL_TITLE_FROM_RENAME, TIME_ZONE,
};

const COPY_FULL_RESPONSE: &str = "copyFullResponse";

#[derive(Default)]
pub(super) struct PersonalTimeSettings {
    pub(super) show_turn_duration: Option<bool>,
    pub(super) format: Option<TimeFormat>,
}

#[derive(Default)]
pub(crate) struct GlobalUiPreferences {
    pub(super) manual_selection_copy: AtomicBool,
    pub(super) show_gitignored_files: AtomicBool,
    pub(super) hide_pr_status_footer: AtomicBool,
}

impl GlobalUiPreferences {
    pub(crate) fn pr_status_footer_enabled(&self) -> bool {
        !self.hide_pr_status_footer.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TimeoutPreset {
    #[default]
    Never,
    Minute,
    FiveMinutes,
    TenMinutes,
}

impl TimeoutPreset {
    pub(crate) const CHOICES: [Self; 4] = [
        Self::Never,
        Self::Minute,
        Self::FiveMinutes,
        Self::TenMinutes,
    ];

    pub(crate) fn parse(value: &str) -> Option<Self> {
        Self::CHOICES
            .into_iter()
            .find(|choice| choice.value() == value)
    }

    pub(crate) fn value(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Minute => "60s",
            Self::FiveMinutes => "5m",
            Self::TenMinutes => "10m",
        }
    }

    pub(crate) fn duration(self) -> Option<Duration> {
        match self {
            Self::Never => None,
            Self::Minute => Some(Duration::from_secs(60)),
            Self::FiveMinutes => Some(Duration::from_secs(300)),
            Self::TenMinutes => Some(Duration::from_secs(600)),
        }
    }
}

impl Settings {
    pub(crate) fn auto_scroll_preference(&self) -> (bool, bool) {
        let (enabled, fixed) = self.boolean_preference("autoScrollEnabled");
        if fixed {
            return (enabled, true);
        }
        let personal = self
            .personal_auto_scroll
            .read()
            .expect("auto-scroll preference");
        (personal.unwrap_or(enabled), false)
    }

    pub(crate) fn save_auto_scroll(&self, user: &Path, enabled: bool) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert("autoScrollEnabled".into(), Value::Bool(enabled));
            Ok(())
        })?;
        *self
            .personal_auto_scroll
            .write()
            .expect("auto-scroll preference") = Some(enabled);
        Ok(())
    }

    pub(crate) fn focus_view(&self, verbose: bool) -> FocusView {
        FocusView {
            enabled: !verbose
                && self
                    .view_mode()
                    .map_or(self.legacy_focus, |mode| mode == "focus"),
            config: self.focus_config.clone(),
        }
    }

    pub(crate) fn verbose_output(&self, flag: bool) -> VerboseOutput {
        let view = self.view_mode().map(|mode| mode == "verbose");
        let (enabled, fixed) = self
            .configured_boolean_preference("verbose")
            .unwrap_or((self.legacy_verbose.unwrap_or(false), false));
        VerboseOutput {
            enabled: flag || view.unwrap_or(enabled),
            personal: (!flag && view.is_none() && !fixed).then(|| self.personal_verbose.clone()),
        }
    }

    pub(crate) fn save_verbose(
        &self,
        user: &Path,
        enabled: bool,
        use_personal: bool,
    ) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert("verbose".into(), Value::Bool(enabled));
            Ok(())
        })?;
        if use_personal {
            *self
                .personal_verbose
                .write()
                .expect("verbose output preference") = Some(enabled);
        }
        Ok(())
    }

    pub(crate) fn copy_full_response(&self) -> bool {
        self.focus_config
            .as_deref()
            .and_then(legacy_global_settings)
            .and_then(|config| config.get(COPY_FULL_RESPONSE)?.as_bool())
            .unwrap_or(false)
    }

    pub(crate) fn save_copy_full_response(&self, enabled: bool) -> io::Result<()> {
        self.save_global_boolean(COPY_FULL_RESPONSE, enabled)
    }

    pub(crate) fn terminal_title_from_rename(&self) -> bool {
        self.boolean_preference(TERMINAL_TITLE_FROM_RENAME).0
    }

    pub(crate) fn terminal_title_disabled(&self) -> bool {
        self.model_environment(DISABLE_TERMINAL_TITLE)
            .as_deref()
            .is_some_and(enabled_switch)
    }

    pub(crate) fn terminal_progress_preference(&self) -> (bool, bool) {
        let (enabled, overridden) = self
            .configured_boolean_preference(TERMINAL_PROGRESS_BAR)
            .unwrap_or((self.legacy_terminal_progress.unwrap_or(true), false));
        if overridden {
            return (enabled, true);
        }
        let personal = self
            .personal_terminal_progress
            .read()
            .expect("terminal progress preference");
        (personal.unwrap_or(enabled), false)
    }

    pub(crate) fn save_terminal_progress(&self, user: &Path, enabled: bool) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(TERMINAL_PROGRESS_BAR.into(), Value::Bool(enabled));
            Ok(())
        })?;
        *self
            .personal_terminal_progress
            .write()
            .expect("terminal progress preference") = Some(enabled);
        Ok(())
    }

    pub(crate) fn reduced_motion_preference(&self) -> (bool, bool) {
        let (enabled, fixed) = self
            .configured_boolean_preference(REDUCED_MOTION)
            .unwrap_or((false, false));
        if fixed {
            return (enabled, true);
        }
        let personal = self
            .personal_reduced_motion
            .read()
            .expect("reduce motion preference");
        (personal.unwrap_or(enabled), false)
    }

    pub(crate) fn save_reduced_motion(
        &self,
        user: &Path,
        enabled: bool,
        use_personal: bool,
    ) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(REDUCED_MOTION.into(), Value::Bool(enabled));
            Ok(())
        })?;
        if use_personal {
            *self
                .personal_reduced_motion
                .write()
                .expect("reduce motion preference") = Some(enabled);
        }
        Ok(())
    }

    pub(crate) fn show_tips_preference(&self) -> (bool, bool) {
        match self.configured_boolean_preference(SHOW_TIPS) {
            Some((enabled, true)) => (enabled, true),
            configured => {
                let personal = *self
                    .personal_show_tips
                    .read()
                    .expect("show tips preference");
                (
                    personal
                        .or(configured.map(|(enabled, _)| enabled))
                        .unwrap_or(true),
                    false,
                )
            }
        }
    }

    pub(crate) fn save_show_tips(&self, user: &Path, enabled: bool) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(SHOW_TIPS.into(), Value::Bool(enabled));
            Ok(())
        })?;
        *self
            .personal_show_tips
            .write()
            .expect("show tips preference") = Some(enabled);
        Ok(())
    }

    pub(crate) fn show_turn_duration_preference(&self) -> (bool, bool) {
        let configured = self.configured_boolean_preference(SHOW_TURN_DURATION);
        if let Some((enabled, true)) = configured {
            return (enabled, true);
        }
        let personal = self
            .personal_time
            .read()
            .expect("personal time settings")
            .show_turn_duration;
        (
            personal
                .or(configured.map(|(enabled, _)| enabled))
                .unwrap_or(true),
            false,
        )
    }

    pub(crate) fn save_show_turn_duration(&self, user: &Path, enabled: bool) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(SHOW_TURN_DURATION.into(), Value::Bool(enabled));
            Ok(())
        })?;
        self.personal_time
            .write()
            .expect("personal time settings")
            .show_turn_duration = Some(enabled);
        Ok(())
    }

    pub(crate) fn theme_preference(&self) -> (Option<&str>, bool) {
        self.layers
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, layer)| {
                Some((
                    Some(layer.get("theme")?.as_str()?),
                    self.personal_layer != Some(index),
                ))
            })
            .unwrap_or_default()
    }

    pub(crate) fn terminal_options(&self) -> tui::terminal_options::TerminalOptions {
        let latest = |key| {
            self.layers
                .iter()
                .rev()
                .find_map(|layer| layer.get(key)?.as_bool())
        };
        tui::terminal_options::TerminalOptions::read(
            |key| self.model_environment(key),
            latest(SYNTAX_HIGHLIGHTING_DISABLED) == Some(true),
            latest(EMOJI_COMPLETION_ENABLED) != Some(false),
        )
    }

    pub(crate) fn spellcheck(&self) -> Option<tui::spellcheck::Config> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get(tui::spellcheck::KEY))
            .and_then(tui::spellcheck::Config::parse)
    }

    pub(super) fn time_zone(&self) -> Option<&str> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get(TIME_ZONE)?.as_str())
            .filter(|zone| !zone.is_empty())
    }

    pub(crate) fn time_format_preference(&self) -> (TimeFormat, bool) {
        let configured = self
            .layers
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, layer)| {
                let value = layer.get(TimeFormat::KEY)?.as_str()?;
                Some((value, self.personal_layer != Some(index)))
            });
        if let Some((value, true)) = configured {
            return (TimeFormat::parse(value), true);
        }
        let personal = self.personal_time.read().expect("personal time settings");
        (
            personal
                .format
                .clone()
                .or_else(|| configured.map(|(value, _)| TimeFormat::parse(value)))
                .unwrap_or_default(),
            false,
        )
    }

    pub(crate) fn save_time_format(&self, user: &Path, format: TimeFormat) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(TimeFormat::KEY.into(), Value::from(format.value()));
            Ok(())
        })?;
        self.personal_time
            .write()
            .expect("personal time settings")
            .format = Some(format);
        Ok(())
    }

    pub(crate) fn away_summary_override(&self) -> Option<bool> {
        match self.model_environment(ENABLE_AWAY_SUMMARY).as_deref() {
            Some("0") => Some(false),
            Some("1") => Some(true),
            _ => None,
        }
    }

    pub(crate) fn away_summary_preference(&self) -> (bool, bool) {
        if let Some(value) = self.away_summary_override() {
            return (value, true);
        }
        let (enabled, overridden) = self.boolean_preference(AWAY_SUMMARY_ENABLED);
        if overridden {
            return (enabled, true);
        }
        let personal = self
            .personal_away_summary
            .read()
            .expect("session recap preference");
        (personal.unwrap_or(enabled), false)
    }

    pub(crate) fn save_away_summary(&self, user: &Path, enabled: bool) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(AWAY_SUMMARY_ENABLED.into(), Value::Bool(enabled));
            Ok(())
        })?;
        *self
            .personal_away_summary
            .write()
            .expect("session recap preference") = Some(enabled);
        Ok(())
    }

    pub(crate) fn prompt_suggestion_override(&self) -> Option<bool> {
        self.model_environment("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION")
            .and_then(|value| {
                crate::prompt_suggestions::parse_switch(&value.trim().to_ascii_lowercase()).ok()
            })
    }

    pub(crate) fn prompt_suggestion_preference(&self) -> (bool, bool) {
        if let Some(enabled) = self.prompt_suggestion_override() {
            return (enabled, true);
        }
        if self.telemetry_opted_out() {
            return (false, false);
        }
        let (enabled, fixed) = self
            .configured_boolean_preference(PROMPT_SUGGESTION_ENABLED)
            .unwrap_or((false, false));
        if fixed {
            return (enabled, true);
        }
        let personal = self
            .personal_prompt_suggestion
            .read()
            .expect("prompt suggestion preference");
        (personal.unwrap_or(enabled), false)
    }

    pub(crate) fn save_prompt_suggestion(&self, user: &Path, enabled: bool) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(PROMPT_SUGGESTION_ENABLED.into(), Value::Bool(enabled));
            Ok(())
        })?;
        *self
            .personal_prompt_suggestion
            .write()
            .expect("prompt suggestion preference") = Some(enabled);
        Ok(())
    }

    pub(crate) fn question_timeout(&self) -> (TimeoutPreset, bool) {
        let configured = self
            .layers
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, layer)| {
                let timeout = TimeoutPreset::parse(layer.get(QUESTION_TIMEOUT)?.as_str()?)?;
                Some((timeout, self.personal_layer != Some(index)))
            });
        if let Some((timeout, true)) = configured {
            return (timeout, true);
        }
        let preference = *self
            .personal_question_timeout
            .read()
            .expect("question timeout");
        (
            preference
                .or(configured.map(|(timeout, _)| timeout))
                .unwrap_or_default(),
            false,
        )
    }

    pub(crate) fn save_question_timeout(
        &self,
        user: &Path,
        timeout: TimeoutPreset,
    ) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(QUESTION_TIMEOUT.into(), Value::from(timeout.value()));
            Ok(())
        })?;
        *self
            .personal_question_timeout
            .write()
            .expect("question timeout") = Some(timeout);
        Ok(())
    }

    pub(crate) fn dialog_expiry(&self) -> (TimeoutPreset, bool) {
        self.directories.config_files.dialog_expiry()
    }

    pub(crate) fn save_dialog_expiry(&self, user: &Path, expiry: TimeoutPreset) -> io::Result<()> {
        let layer = update_settings_file(user, "settings.json", |object| {
            object.insert(DIALOG_EXPIRY.into(), Value::from(expiry.value()));
            Ok(object.clone())
        })?;
        self.directories
            .config_files
            .saved(&user.join("settings.json"), &layer, &[DIALOG_EXPIRY]);
        Ok(())
    }

    pub(crate) fn cross_session_inbound(&self) -> (Option<crate::peer_messaging::Inbound>, bool) {
        self.directories.config_files.cross_session_inbound()
    }

    pub(crate) fn save_cross_session_inbound(
        &self,
        user: &Path,
        inbound: crate::peer_messaging::Inbound,
    ) -> io::Result<()> {
        let layer = update_settings_file(user, "settings.json", |object| {
            object.insert(CROSS_SESSION_INBOUND.into(), Value::from(inbound.label()));
            Ok(object.clone())
        })?;
        self.directories.config_files.saved(
            &user.join("settings.json"),
            &layer,
            &[CROSS_SESSION_INBOUND],
        );
        Ok(())
    }
}
