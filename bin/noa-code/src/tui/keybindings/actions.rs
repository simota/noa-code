use crossterm::event::KeyCode;
use serde_json::Value;

use crate::tui::transcript::ScrollAction;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) enum Shortcut {
    SwitchView,
    TogglePin,
    Find,
    Rename,
    PreviousGroup,
    NextGroup,
    ExternalEditor,
    Undo,
    PasteImage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) enum ScrollKey {
    Line(isize),
    HalfPage(isize),
    FullPage(isize),
    Top,
    Bottom,
    Copy,
    Clear,
    Extend(KeyCode),
    Unbound,
}

impl ScrollKey {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        use KeyCode::*;
        Some(match value.as_str()? {
            "scroll:lineUp" => Self::Line(-1),
            "scroll:lineDown" => Self::Line(1),
            "scroll:pageUp" | "scroll:halfPageUp" => Self::HalfPage(-1),
            "scroll:pageDown" | "scroll:halfPageDown" => Self::HalfPage(1),
            "scroll:fullPageUp" => Self::FullPage(-1),
            "scroll:fullPageDown" => Self::FullPage(1),
            "scroll:top" => Self::Top,
            "scroll:bottom" => Self::Bottom,
            "selection:copy" => Self::Copy,
            "selection:clear" => Self::Clear,
            "selection:extendLeft" => Self::Extend(Left),
            "selection:extendRight" => Self::Extend(Right),
            "selection:extendUp" => Self::Extend(Up),
            "selection:extendDown" => Self::Extend(Down),
            "selection:extendLineStart" => Self::Extend(Home),
            "selection:extendLineEnd" => Self::Extend(End),
            _ => return None,
        })
    }

    pub(in crate::tui) fn movement(self, height: usize) -> Option<ScrollAction> {
        Some(match self {
            Self::Line(delta) => ScrollAction::Move(delta),
            Self::HalfPage(delta) => ScrollAction::Move(delta * height.div_ceil(2).max(1) as isize),
            Self::FullPage(delta) => ScrollAction::Move(delta * height.max(1) as isize),
            Self::Top => ScrollAction::Start,
            Self::Bottom => ScrollAction::End,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) enum HistoryKey {
    Next,
    Accept,
    Cancel,
    Execute,
    CycleScope,
}

impl HistoryKey {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        Some(match value.as_str()? {
            "historySearch:next" => Self::Next,
            "historySearch:accept" => Self::Accept,
            "historySearch:cancel" => Self::Cancel,
            "historySearch:execute" => Self::Execute,
            "historySearch:cycleScope" => Self::CycleScope,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) enum TranscriptKey {
    Exit,
    ToggleShowAll,
}

impl TranscriptKey {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        Some(match value.as_str()? {
            "transcript:exit" => Self::Exit,
            "transcript:toggleShowAll" => Self::ToggleShowAll,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) enum SelectKey {
    Next,
    Previous,
    PageUp,
    PageDown,
    First,
    Last,
    Accept,
    Cancel,
    Unbound,
}

impl SelectKey {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        if value.is_null() {
            return Some(Self::Unbound);
        }
        Some(match value.as_str()? {
            "select:next" => Self::Next,
            "select:previous" => Self::Previous,
            "select:pageUp" => Self::PageUp,
            "select:pageDown" => Self::PageDown,
            "select:first" => Self::First,
            "select:last" => Self::Last,
            "select:accept" => Self::Accept,
            "select:cancel" => Self::Cancel,
            _ => return None,
        })
    }

    pub(in crate::tui) fn move_selection(
        self,
        current: usize,
        len: usize,
        page: usize,
    ) -> Option<usize> {
        Some(match self {
            Self::Next => (current + 1) % len,
            Self::Previous => current.checked_sub(1).unwrap_or(len - 1),
            Self::PageUp => current.saturating_sub(page),
            Self::PageDown => current.saturating_add(page).min(len - 1),
            Self::First => 0,
            Self::Last => len - 1,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) enum AutocompleteKey {
    Accept,
    Dismiss,
    Previous,
    Next,
    Unbound,
}

impl AutocompleteKey {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        if value.is_null() {
            return Some(Self::Unbound);
        }
        Some(match value.as_str()? {
            "autocomplete:accept" => Self::Accept,
            "autocomplete:dismiss" => Self::Dismiss,
            "autocomplete:previous" => Self::Previous,
            "autocomplete:next" => Self::Next,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy)]
pub(in crate::tui) enum AutocompleteScope {
    Inline,
    Menu,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) enum ConfirmKey {
    Yes,
    No,
    Previous,
    Next,
    Toggle,
    NextField,
    PreviousField,
    CycleMode,
    Unbound,
}

impl ConfirmKey {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        if value.is_null() {
            return Some(Self::Unbound);
        }
        Some(match value.as_str()? {
            "confirm:yes" => Self::Yes,
            "confirm:no" => Self::No,
            "confirm:previous" => Self::Previous,
            "confirm:next" => Self::Next,
            "confirm:toggle" => Self::Toggle,
            "confirm:nextField" => Self::NextField,
            "confirm:previousField" => Self::PreviousField,
            "confirm:cycleMode" => Self::CycleMode,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy)]
pub(in crate::tui) enum KeyContext {
    Autocomplete,
    Chat,
    ChatAndScroll,
    ChatAndDiff,
    Confirmation { text_field: bool },
    ExternalEditor,
    Help,
    HistorySearch,
    KillAgents,
    QuestionAnswer,
    Redraw,
    Select { text_field: bool },
    Settings,
    Tabs,
    Transcript,
    TranscriptAndScroll,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) enum TabKey {
    Next,
    Previous,
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::tui) enum ChatKey {
    Waiting,
    Canceled,
    ExternalEditor,
    Stash,
    Undo,
    PasteImage,
    KillAgents,
    CycleDiffBase,
    Redraw,
    HistorySearch,
    DismissHelp,
    History(HistoryKey),
    PreviousHistory,
    NextHistory,
    Submit,
    Newline,
    Unbound,
    QueueSubmit,
    SendNow,
    Command(String),
    Scroll(ScrollKey),
    Transcript(TranscriptKey),
    Tab(TabKey),
    Select(SelectKey),
    Autocomplete(AutocompleteKey),
    Confirm(ConfirmKey),
    Pass,
}
