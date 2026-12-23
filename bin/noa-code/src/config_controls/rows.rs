use super::{
    Controls, MENU, Setting,
    choices::{
        CROSS_SESSION_INBOUND_LABEL, DIALOG_EXPIRY_LABEL, DIFF_TOOL_LABEL, EDITOR_MODE_CHOICES,
        EDITOR_MODE_LABEL, NOTIFICATION_CHOICES, QUESTION_TIMEOUT_LABEL, TIME_FORMAT_LABEL,
    },
};
use crate::{
    peer_messaging::Inbound,
    settings::{DiffTool, TimeoutPreset},
    tui,
    wall_clock::TimeFormat,
};

pub(super) struct MenuRows {
    pub(super) labels: Vec<String>,
    pub(super) menu: Vec<Option<Setting>>,
    pub(super) theme_index: Option<usize>,
    pub(super) time_format_index: usize,
    pub(super) time_format: TimeFormat,
    pub(super) time_format_lock: Option<&'static str>,
    pub(super) question_timeout: Option<(usize, TimeoutPreset)>,
    pub(super) inbound: Option<(usize, Option<Inbound>)>,
    pub(super) dialog_expiry: Option<(usize, TimeoutPreset)>,
    pub(super) notifications_index: usize,
    pub(super) notification_selected: Option<usize>,
    pub(super) notification_overridden: bool,
    pub(super) editor_context_index: usize,
    pub(super) editor_mode_index: usize,
    pub(super) vim: bool,
    pub(super) editor_mode_lock: Option<&'static str>,
    pub(super) diff_index: Option<usize>,
    pub(super) diff_tool: DiffTool,
    pub(super) diff_lock: Option<&'static str>,
}

type OverridableRows = (
    Option<(usize, TimeoutPreset)>,
    Option<(usize, Option<Inbound>)>,
    Option<(usize, TimeoutPreset)>,
);

fn locked_row(label: &str, value: &str, lock: Option<&'static str>) -> String {
    let mut row = format!("{label}  {value}");
    if let Some(reason) = lock {
        row.push_str(" · ");
        row.push_str(reason);
    }
    row
}

impl Controls<'_> {
    fn setting_row(
        &self,
        setting: Option<Setting>,
        model: &str,
        thinking_lock: Option<&'static str>,
    ) -> String {
        let Some(setting) = setting else {
            return format!("Model  {}", tui::safe_text(model));
        };
        if matches!(setting, Setting::Thinking)
            && let Some(reason) = thinking_lock
        {
            return format!("{}  {reason}", setting.label());
        }
        let state = if self.enabled(setting) { "On" } else { "Off" };
        match self.fixed(setting, thinking_lock) {
            Some(reason) => format!("{}  {state} · {reason}", setting.label()),
            None => format!("{}  {state}", setting.label()),
        }
    }

    fn overridable_rows(&self, labels: &mut Vec<String>) -> OverridableRows {
        let (timeout, timeout_overridden) = self.settings.question_timeout();
        let question_timeout = (!timeout_overridden).then(|| {
            let index = labels.len();
            labels.push(format!("{QUESTION_TIMEOUT_LABEL}  {}", timeout.value()));
            (index, timeout)
        });
        let (inbound, inbound_overridden) = self.settings.cross_session_inbound();
        let inbound = (!inbound_overridden).then(|| {
            let index = labels.len();
            labels.push(format!(
                "{CROSS_SESSION_INBOUND_LABEL}  {}",
                inbound.map_or("automatic", Inbound::label)
            ));
            (index, inbound)
        });
        let (dialog_expiry, expiry_overridden) = self.settings.dialog_expiry();
        let dialog_expiry = (!expiry_overridden).then(|| {
            let index = labels.len();
            labels.push(format!("{DIALOG_EXPIRY_LABEL}  {}", dialog_expiry.value()));
            (index, dialog_expiry)
        });
        (question_timeout, inbound, dialog_expiry)
    }

    pub(super) fn menu_rows(
        &self,
        rich: bool,
        model: &str,
        thinking_lock: Option<&'static str>,
    ) -> MenuRows {
        let menu: Vec<_> = MENU
            .into_iter()
            .filter(|setting| match setting {
                Some(Setting::DefaultAgentsView) => self.global_agents_config.is_some(),
                Some(Setting::AutoScroll | Setting::CopyOnSelect) => self.fullscreen,
                _ => true,
            })
            .collect();
        let mut labels = menu
            .iter()
            .copied()
            .map(|setting| self.setting_row(setting, model, thinking_lock))
            .collect::<Vec<_>>();
        if let Some(styles) = self.output_styles {
            labels.push(format!(
                "Output style  {}",
                tui::safe_text(&styles.active_name())
            ));
        }
        let theme_index = self.themes.map(|themes| {
            let index = labels.len();
            labels.push(format!("Theme  {}", themes.active_name()));
            index
        });
        let (time_format, time_format_fixed) = self.settings.time_format_preference();
        let time_format_lock = self.notification_lock(time_format_fixed);
        let time_format_index = labels.len();
        labels.push(locked_row(
            TIME_FORMAT_LABEL,
            time_format.label(),
            time_format_lock,
        ));
        let (question_timeout, inbound, dialog_expiry) = self.overridable_rows(&mut labels);
        let mut notifications_index = labels.len();
        let (preferred, notification_overridden) = self.settings.notification_preference();
        let notification_selected = NOTIFICATION_CHOICES
            .iter()
            .position(|(value, _)| *value == preferred);
        let notification_label = notification_selected.map_or_else(
            || tui::safe_text(&preferred),
            |index| NOTIFICATION_CHOICES[index].1.to_owned(),
        );
        labels.push(locked_row(
            "Local notifications",
            &notification_label,
            self.notification_lock(notification_overridden),
        ));
        let setting = Setting::ExternalEditorContext;
        let state = if self.enabled(setting) { "On" } else { "Off" };
        let editor_context_label = format!("{}  {state}", setting.label());
        let editor_context_index = if rich {
            notifications_index
        } else {
            labels.len()
        };
        let editor_mode_index = editor_context_index + 1;
        let (vim, editor_mode_fixed) = self.settings.vim_preference();
        let editor_mode_lock = self.notification_lock(editor_mode_fixed);
        let editor_mode_label = EDITOR_MODE_CHOICES[usize::from(vim)].0;
        let editor_mode_row = locked_row(EDITOR_MODE_LABEL, editor_mode_label, editor_mode_lock);
        labels.splice(
            editor_context_index..editor_context_index,
            [editor_context_label, editor_mode_row],
        );
        if rich {
            notifications_index += 2;
        }
        let (diff_tool, fixed) = self.settings.diff_tool();
        let diff_lock = self.notification_lock(fixed);
        let diff_index = self.ide.filter(|ide| ide.can_review_diff()).map(|_| {
            let index = labels.len();
            labels.push(locked_row(DIFF_TOOL_LABEL, diff_tool.value(), diff_lock));
            index
        });
        MenuRows {
            labels,
            menu,
            theme_index,
            time_format_index,
            time_format,
            time_format_lock,
            question_timeout,
            inbound,
            dialog_expiry,
            notifications_index,
            notification_selected,
            notification_overridden,
            editor_context_index,
            editor_mode_index,
            vim,
            editor_mode_lock,
            diff_index,
            diff_tool,
            diff_lock,
        }
    }
}
