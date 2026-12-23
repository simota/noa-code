use std::io;

use crate::{peer_messaging::Inbound, settings::TimeoutPreset, tui};

pub(super) const NOTIFICATION_CHOICES: [(&str, &str); 7] = [
    ("auto", "Automatic"),
    ("terminal_bell", "Terminal bell"),
    ("iterm2", "iTerm2"),
    ("iterm2_with_bell", "iTerm2 and terminal bell"),
    ("kitty", "Kitty"),
    ("ghostty", "Ghostty"),
    ("notifications_disabled", "Disabled"),
];
pub(super) const QUESTION_TIMEOUT_LABEL: &str = "Question auto-continue timeout";
pub(super) const CROSS_SESSION_INBOUND_LABEL: &str = "Messages from your other sessions";
pub(super) const INBOUND_CHOICES: [Inbound; 3] = [Inbound::Accept, Inbound::Hold, Inbound::Refuse];
pub(super) const DIALOG_EXPIRY_LABEL: &str = "Dialog expiry";
pub(super) const EDITOR_MODE_LABEL: &str = "Editor mode";
pub(super) const DIFF_TOOL_LABEL: &str = "Diff tool";
pub(super) const TIME_FORMAT_LABEL: &str = "Time format";
pub(super) const EDITOR_MODE_CHOICES: [(&str, bool); 2] = [("Normal", false), ("Vim", true)];

pub(super) fn choose_timeout(
    label: &str,
    value: TimeoutPreset,
) -> io::Result<Option<TimeoutPreset>> {
    let choices = TimeoutPreset::CHOICES.map(|choice| (choice.value(), false));
    let selected = TimeoutPreset::CHOICES
        .iter()
        .position(|choice| *choice == value)
        .expect("supported timeout preset");
    Ok(tui::select_menu_item_at(label, &choices, false, selected)?
        .map(|(index, _)| TimeoutPreset::CHOICES[index]))
}
