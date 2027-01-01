use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use crossterm::cursor::MoveToColumn;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use crossterm::execute;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use futures_util::future::BoxFuture;
use noa_code_anthropic::FastModeCooldown;

use super::command_output::{self, CommandOutput};
use super::completion::{Commands, Dismissed, Suggestions, VimMenu};
use super::exit_confirmation::Decision;
use super::history_search;
use super::issue_links;
use super::keybindings::{
    AutocompleteKey, ChatInput, ChatKey, ConfirmKey, KeyContext, SEQUENCE_TIMED_OUT,
    WAITING_FOR_KEY,
};
use super::notification_channel::{NotificationChannel, PendingNotification};
use super::prose;
use super::render::{self, Markdown};
use super::terminal_events as event;
use super::text::colors_enabled;
use super::transcript::{self, Live, View};
use super::{
    Action, BackgroundRequest, Composer, DraftLayout, Editor, EditorWorkspace, InputMode,
    PendingInputs, Prompt, PromptMode, QueuedDraft, VimKey, add_dir_command, add_directory,
    checklist_key, color_command, complete_command, cycle_permission_key, edit_key,
    matching_commands, matching_mentions, side_question, thinking_key, thinking_result,
};
use super::{command_result, screen_reader, status_command};
use crate::permission_controls;
use crate::runtime::active_interrupt;
use crate::settings::{DirectorySettings, VisibleTip};
use crate::shell_mode::BackgroundKey;
use crate::side_questions;
use crate::{background_tasks, model_controls};

mod activity;
mod dialog;
mod events;
mod input;
mod local_commands;
mod output_capture;
mod panel;
mod response_line;
mod response_preview;
mod session;
#[cfg(test)]
mod tests;

pub(super) use activity::activity;
pub(crate) use activity::elapsed;
pub use activity::{begin_activity, end_activity, set_activity};
use dialog::dialog_active;
pub(super) use dialog::record_input;
pub(crate) use dialog::{
    IdlePrompt, dialog_requested, try_idle_input, wait_for_dialog, wait_for_idle_dialog,
    with_async_dialog, with_idle_notification,
};
pub use dialog::{take_dialog_shown, with_dialog};
use input::{WORKING_INPUT, WorkingCommand, WorkingInput, WorkingMatches};
use local_commands::{Local, local_command};
use panel::WorkingPanel;
pub use response_line::ResponseLine;
pub use session::{while_working, while_working_with_side};

pub(super) struct WorkingFooter<'a> {
    pub(super) goal_seconds: Option<u64>,
    pub(super) verb: &'a str,
    pub(super) tip: Option<VisibleTip<'a>>,
    pub(super) queued: Vec<String>,
    pub(super) footer_links: Option<&'a super::footer_links::Shared>,
    pub(super) command: Option<status_command::Frame<'a>>,
    pub(super) branch: Option<super::status::BranchFooter<'a>>,
    pub(super) permission_mode: &'static str,
    focus: bool,
    fullscreen: Option<&'a Arc<Mutex<transcript::FullscreenScroll>>>,
    auto_scroll: bool,
    copy_on_select: bool,
    pub(super) verbose: bool,
    pub(super) transcript: Option<&'a Live>,
    pub(super) teammate: Option<&'a Live>,
    diff_panel: &'a super::diff_panel::Shared,
    wheel: &'a super::WheelPreferences,
}
