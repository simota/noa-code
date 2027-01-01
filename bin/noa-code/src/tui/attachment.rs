use std::collections::{HashSet, VecDeque};
use std::io::{self, IsTerminal, Write};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use crossterm::cursor::{MoveTo, Show};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent};
use crossterm::queue;
use crossterm::style::Color;
use crossterm::terminal::{Clear, ClearType};
use noa_code_noa::{AgentState, Reporter, TerminalTab};
use serde_json::Value;
use tokio::sync::oneshot;
use unicode_width::UnicodeWidthStr;

use super::agent_view::{Terminal, dimensions, write_row};
use super::diff_panel;
use super::exit_confirmation::Decision;
use super::file_preview;
use super::history_search;
use super::issue_links;
use super::keybindings::{
    ChatInput, ChatKey, KeyContext, SEQUENCE_TIMED_OUT, ScrollKey, WAITING_FOR_KEY,
};
use super::side_question_panel::Panel;
use super::terminal_events as event;
use super::transcript::{
    Disclosure, FullscreenRows, FullscreenScroll, PromptLine, RowPosition, ScrollAction,
    TranscriptRow,
};
use super::{
    Action, Editor, QueuedDraft, VimKey, edit_key, safe_line, safe_text, split_command, transcript,
};
use super::{approval_choices, questionnaire};
use crate::background_sessions::{
    Attachment, AttachmentState, local_command_notice, loop_wakeup_notice, resolved_file_link,
};
use crate::model_controls::ModelPickerReply;
use crate::side_questions::attached::{self as side_questions, Snapshot};
use crate::wall_clock::TimeFormat;

mod commands;
mod goal;
mod input;
mod output;
mod paint;
mod requests;
mod run;
mod side_panels;
mod tasks;
#[cfg(test)]
mod tests;

use commands::{Context, Submission, run_command};
use goal::{GoalState, goal_heading};
use input::Step;
pub(crate) use run::run;

const PROMPT: &str = "noa-code> ";
const OUTPUT_LINES: usize = 512;

#[derive(Default)]
struct View {
    draft: Editor,
    chat: ChatInput,
    approval: Option<String>,
    approval_buttons: super::approval_choices::Buttons,
    chat_draft: Option<Editor>,
    lines: VecDeque<transcript::DisplayLine>,
    max_prose_width: Option<usize>,
    footer_links: Option<super::footer_links::Shared>,
    show_turn_duration: bool,
    time_format: TimeFormat,
    turn_summary: Option<String>,
    first_line: usize,
    received_messages: usize,
    replayed_prompt: Option<(String, std::ops::Range<usize>)>,
    issue_host: Option<issue_links::Host>,
    streaming: String,
    last_reply: String,
    notice: String,
    wakeup_request: Option<String>,
    recall_request: Option<String>,
    model_picker_request: Option<String>,
    status_request: Option<String>,
    kill_agents_request: Option<String>,
    context_request: Option<(String, bool)>,
    context_panel: Option<transcript::Panel>,
    diff_panel: diff_panel::Panel,
    diff_region: Option<(u16, u16, u16)>,
    scroll_speed_panel: Option<transcript::Panel>,
    side_client: Option<side_questions::Client>,
    side_panel: Option<(Panel, Snapshot)>,
    task_panel: Option<tasks::Panel>,
    side_dismissed: bool,
    side_requested: bool,
    scroll: FullscreenScroll,
    selection: super::mouse::Selection,
    link_mouse: file_preview::LinkMouse,
    links: file_preview::Links,
    file_link_requests: HashSet<String>,
    preview_request: Option<oneshot::Receiver<io::Result<file_preview::Preview>>>,
    copy_on_select: bool,
    follow_disabled: bool,
    output_height: usize,
    full_peer_messages: bool,
    peer_disclosures: Vec<(u16, Disclosure, RowPosition)>,
    jump_to_bottom: Option<(u16, usize)>,
    previous_prompt: Option<(usize, RowPosition)>,
    approval_scroll: usize,
    goal: GoalState,
    focus: crate::settings::FocusView,
    focus_content: Option<Arc<transcript::FocusContent>>,
    focus_report: Option<(String, Color)>,
    focus_error: Option<String>,
}
