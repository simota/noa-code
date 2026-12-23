use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use crossterm::cursor::{MoveTo, Show};
use crossterm::style::Print;
use crossterm::terminal::LeaveAlternateScreen;
use noa_code_tools::ClaudePermissionMode;
use serde_json::Value;

use super::*;
use crate::{
    agent_profiles, background_sessions as jobs, managed_sessions, sessions, worktree::Repository,
};
use jobs::pull_requests::Status as PullRequestStatus;

use super::exit_confirmation::Decision;
use super::keybindings::{
    AutocompleteKey, AutocompleteScope, ChatChord, ChatKey, KeyContext, Keybindings, Shortcut,
    WAITING_FOR_KEY,
};

mod child;
mod completion;
mod dispatch;
mod keys;
mod navigation;
mod notifications;
mod paint;
mod resume;
mod rows;
mod run;
mod screen;
mod submit;
mod targets;
mod view;

use child::Child;
pub(crate) use dispatch::Dispatch;
use dispatch::{dispatch_setting, option};
use navigation::{InventoryCache, moved_selection, refresh_suggestions};
use resume::{pick_saved_session, resume_past_session};
use rows::{Filters, Group, Line, Row, Selection, filters, rank, remove_group};
use run::status_message;
pub(crate) use run::{Start, run, run_from_startup};
pub(super) use screen::{Screen, Terminal, dimensions, write_row};
use submit::{Launch, Submission, Submitted, submit};
use view::{
    INPUT_CONFIRMATION_TIME, PRELOAD_PROMPT_BYTES, PeekDraft, RemovalConfirmation, Rename, View,
};
