use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use noa_code_agent::ReplyMetadata;
use noa_code_core::FileLineChanges;

use super::issue_links;
use super::{clip_with_ellipsis, label, mouse};
use crate::wall_clock::TimeFormat;

mod advisor;
mod blocks;
mod build;
mod cache;
mod display_line;
mod edit_reviews;
mod focus;
mod fullscreen;
mod help;
mod live;
mod notices;
mod rows;
mod screens;
mod scrollback;
mod search;
mod section;
#[cfg(test)]
mod tests;
mod view;
mod wrap;
pub(crate) use advisor::advisor_status;
pub(super) use display_line::{DisplayLine, PromptLine, display_lines, previous_prompt_title};
pub(crate) use edit_reviews::{RejectedEdits, record_rejected_edit, with_edit_reviews};
pub(crate) use focus::FocusContent;
pub(super) use fullscreen::{FullscreenRows, FullscreenScroll, ScrollAction};
pub(super) use live::AgentViewExit;
pub(crate) use live::{Live, LiveShell};
pub(crate) use notices::{Notices, Tone};
pub(super) use rows::{Disclosure, MessageHover, RowPosition, ScreenRow, TranscriptRow};
use section::Section;
use view::Action;
pub(crate) use view::SCROLL_SPEED_REQUIRES_FULLSCREEN;
pub(super) use view::{Panel, View};
pub(super) use wrap::{prose_width, wrap, wrap_display_lines, wrap_linked, wrap_words};

pub(super) fn shortcut(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && key.code == KeyCode::Char('o')
        && key.modifiers == KeyModifiers::CONTROL
}

#[derive(Clone, Default)]
pub(crate) struct Transcript {
    sections: Vec<Section>,
    prompt_sections: Vec<usize>,
    rejected_edits: RejectedEdits,
    notices: Notices,
    message_index: usize,
    visible_messages: usize,
    calls: HashMap<String, (String, usize)>,
    results: HashMap<usize, usize>,
    paired_results: HashSet<usize>,
    partial: String,
    streaming_rows: cache::StreamingRows,
    section_rows: cache::SectionRows,
    advisor_activity: Option<String>,
    next_task: Option<(String, Option<String>)>,
    next_reply: Option<ReplyMetadata>,
    presentation: Presentation,
    final_reply: Option<Range<usize>>,
    scrollback: scrollback::Scrollback,
    line_changes: FileLineChanges,
}

#[derive(Clone, Default, PartialEq)]
struct Presentation {
    issue_host: Option<issue_links::Host>,
    pr_url_template: Option<Arc<str>>,
    max_prose_width: Option<usize>,
    time_format: TimeFormat,
    fullscreen_edit_reviews: bool,
}
