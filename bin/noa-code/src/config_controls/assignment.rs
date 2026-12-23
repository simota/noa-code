use super::{
    Controls, SETTINGS, Setting,
    choices::{
        DIALOG_EXPIRY_LABEL, DIFF_TOOL_LABEL, EDITOR_MODE_CHOICES, EDITOR_MODE_LABEL,
        NOTIFICATION_CHOICES, QUESTION_TIMEOUT_LABEL, TIME_FORMAT_LABEL,
    },
};
use crate::{
    settings::{self, DIALOG_EXPIRY, DiffTool, EDITOR_MODE, QUESTION_TIMEOUT, TimeoutPreset},
    tui,
    wall_clock::TimeFormat,
};

fn parse_toggle(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Some(true),
        "false" | "off" | "no" | "0" => Some(false),
        _ => None,
    }
}

impl Controls<'_> {
    pub(crate) async fn apply_settings(
        &mut self,
        argument: &str,
        mut configure_model: impl AsyncFnMut(Option<&str>) -> String,
    ) -> String {
        if matches!(argument, "" | "--help" | "-h" | "help") {
            return self.usage();
        }
        let mut reports = Vec::new();
        for assignment in argument.split_whitespace() {
            reports.push(
                self.apply_assignment(assignment, &mut configure_model)
                    .await,
            );
        }
        reports.join("\n")
    }

    async fn apply_assignment(
        &mut self,
        assignment: &str,
        configure_model: &mut impl AsyncFnMut(Option<&str>) -> String,
    ) -> String {
        let Some((key, value)) = assignment.split_once('=') else {
            return format!(
                "Expected key=value, got {:?}. Run /config to see what's available.",
                tui::safe_text(assignment)
            );
        };
        if key.eq_ignore_ascii_case("model") {
            return configure_model(Some(value)).await;
        }
        if key.eq_ignore_ascii_case("outputStyle")
            && let Some(styles) = self.output_styles
        {
            return styles.select(value);
        }
        if key.eq_ignore_ascii_case("theme")
            && let Some(themes) = self.themes
        {
            return themes.select(value);
        }
        if key.eq_ignore_ascii_case("preferredNotifChannel") {
            return self.save_notification(value).await;
        }
        if key.eq_ignore_ascii_case(QUESTION_TIMEOUT) {
            return match TimeoutPreset::parse(value) {
                Some(timeout) => self.save_question_timeout(timeout),
                None => format!("{QUESTION_TIMEOUT_LABEL} takes never, 60s, 5m, or 10m."),
            };
        }
        if key.eq_ignore_ascii_case(DIALOG_EXPIRY) {
            return match TimeoutPreset::parse(value) {
                Some(expiry) => self.save_dialog_expiry(expiry),
                None => format!("{DIALOG_EXPIRY_LABEL} takes never, 60s, 5m, or 10m."),
            };
        }
        if key.eq_ignore_ascii_case(EDITOR_MODE) {
            return EDITOR_MODE_CHOICES
                .iter()
                .find(|(label, _)| label.eq_ignore_ascii_case(value))
                .map_or_else(
                    || format!("{EDITOR_MODE_LABEL} takes normal or vim."),
                    |&(_, vim)| self.save_editor_mode(vim),
                );
        }
        if key.eq_ignore_ascii_case(DiffTool::KEY) {
            return DiffTool::parse(value).map_or_else(
                || format!("{DIFF_TOOL_LABEL} takes auto or terminal."),
                |tool| self.save_diff_tool(tool),
            );
        }
        if key.eq_ignore_ascii_case(settings::AUTO_CONNECT_IDE)
            || key.eq_ignore_ascii_case(settings::AUTO_INSTALL_IDE_EXTENSION)
        {
            return self.apply_ide_setting(key, value);
        }
        if key.eq_ignore_ascii_case(crate::workflows::KEYWORD_TRIGGER_ENABLED) {
            return self.apply_keyword_trigger(value);
        }
        if key.eq_ignore_ascii_case(crate::workflows::SIZE_GUIDELINE) {
            return self.apply_size_guideline(value);
        }
        if key.eq_ignore_ascii_case(TimeFormat::KEY) {
            return match TimeFormat::preset(value) {
                Some(format) => self.save_time_format(format),
                None => {
                    format!("{TIME_FORMAT_LABEL} takes auto, 12-hour, 24-hour, or 24-hour-utc.")
                }
            };
        }
        let setting = SETTINGS.into_iter().find(|setting| {
            (setting.key().eq_ignore_ascii_case(key)
                || matches!(setting, Setting::Thinking)
                    && key.eq_ignore_ascii_case("alwaysThinkingEnabled"))
                && self.supports_assignment(*setting)
        });
        let Some(setting) = setting else {
            return format!(
                "{} isn't a /config setting. Run /config to see what's available.",
                tui::safe_text(key)
            );
        };
        let Some(enabled) = parse_toggle(value) else {
            return format!(
                "{} takes true or false, not {:?}.",
                setting.label(),
                tui::safe_text(value)
            );
        };
        self.save(setting, enabled)
    }

    fn apply_ide_setting(&self, key: &str, value: &str) -> String {
        let target_key = if key.eq_ignore_ascii_case(settings::AUTO_CONNECT_IDE) {
            settings::AUTO_CONNECT_IDE
        } else {
            settings::AUTO_INSTALL_IDE_EXTENSION
        };
        let Some(enabled) = parse_toggle(value) else {
            return format!(
                "{target_key} takes true or false, not {:?}.",
                tui::safe_text(value)
            );
        };
        let Some(path) = crate::mcp::global_config(self.user) else {
            return "Global config path is unavailable.".into();
        };
        let (Some(dir), Some(file)) = (
            path.parent(),
            path.file_name().and_then(std::ffi::OsStr::to_str),
        ) else {
            return "Global config path is unavailable.".into();
        };
        match settings::update_settings_file(dir, file, |object| {
            object.insert(target_key.into(), serde_json::Value::Bool(enabled));
            Ok(())
        }) {
            Ok(()) => format!("{target_key} set to {enabled}."),
            Err(error) => format!("Cannot update {}: {error}", path.display()),
        }
    }

    fn apply_keyword_trigger(&self, value: &str) -> String {
        let Some(enabled) = parse_toggle(value) else {
            return format!(
                "Ultracode keyword trigger takes true or false, not {:?}.",
                tui::safe_text(value)
            );
        };
        let Some(user) = self.user else {
            return "User settings directory is unavailable.".into();
        };
        match crate::workflows::save_keyword_trigger(user, enabled) {
            Ok(()) => format!("Ultracode keyword trigger set to {enabled}."),
            Err(error) => error,
        }
    }

    fn apply_size_guideline(&self, value: &str) -> String {
        let (_, from_settings) = self.settings.workflow_size_guideline();
        if from_settings {
            return "Dynamic workflow size is set by a settings file.".into();
        }
        match crate::workflows::SizeGuideline::parse(value) {
            Some(guideline) => match crate::workflows::save_size_guideline(self.user, guideline) {
                Ok(()) => format!("Dynamic workflow size set to {}.", guideline.as_str()),
                Err(error) => error,
            },
            None => "Dynamic workflow size takes unrestricted, small, medium, or large.".into(),
        }
    }

    pub(super) fn usage(&self) -> String {
        let mut lines = vec!["Usage: /config key=value [key=value ...]".into()];
        lines.extend(
            SETTINGS
                .into_iter()
                .filter(|&setting| self.supports_assignment(setting))
                .map(|setting| format!("  {}=true|false", setting.key())),
        );
        lines.push("  model=<alias>".into());
        if self.output_styles.is_some() {
            lines.push("  outputStyle=<style>".into());
        }
        if self.themes.is_some() {
            lines.push("  theme=<name>".into());
        }
        lines.push(format!(
            "  preferredNotifChannel={}",
            NOTIFICATION_CHOICES.map(|(key, _)| key).join("|")
        ));
        lines.push(format!("  {QUESTION_TIMEOUT}=never|60s|5m|10m"));
        lines.push(format!("  {DIALOG_EXPIRY}=never|60s|5m|10m"));
        lines.push(format!("  {EDITOR_MODE}=normal|vim"));
        lines.push(format!("  {}=auto|terminal", DiffTool::KEY));
        lines.push(format!(
            "  {}=auto|12-hour|24-hour|24-hour-utc",
            TimeFormat::KEY
        ));
        lines.join("\n")
    }
}
