use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noa_code_tools::PermissionRules;
use tokio::sync::oneshot;

use super::file_preview;
use crate::review::PromptDiff;
pub(super) use crate::review::RESTRICTED;
use crate::review::comparison::{Snapshot as ComparisonSnapshot, Workspace};

mod dialog;
mod paint;
mod panel;
mod parse;
mod patch;
mod picker;
#[cfg(test)]
mod tests;

pub(super) use dialog::{Dialog, DialogAction, NO_UNCOMMITTED_CHANGES, report};
use parse::{parse, test_or_generated};
use patch::PatchLine;
pub(super) use patch::{rejected_line_colors, write_diff, write_wrapped_diff};
use picker::Picker;

pub(super) const MIN_COLUMNS: u16 = 110;
const AUTOMATIC_COLUMNS: u16 = 144;
const REFRESH: Duration = Duration::from_millis(650);
const PREFERENCES: &str = "diff-panel.json";
const ASK: &str = "Attach diff";
const ASKED: &str = "Diff attached";
const PICKER: &str = "Turns ▾";

pub(super) type Shared = Arc<Mutex<Panel>>;
type Snapshot = Result<Files, String>;
type PendingView = (Vec<u64>, Option<Snapshot>);

pub(super) fn accepts_attachment(text: &str, slash_commands: bool) -> bool {
    let text = text.trim_start();
    !text.is_empty()
        && !(slash_commands && text.starts_with('/'))
        && crate::shell_mode::command(text).is_none()
}

pub(super) fn region(columns: u16, rows: u16) -> Option<(u16, u16, u16)> {
    if columns < MIN_COLUMNS || rows < 6 {
        return None;
    }
    let width = (columns.saturating_mul(2) / 5).min(80);
    Some((columns - 1 - width, width, rows))
}

#[derive(Default)]
pub(super) struct Panel {
    source: Option<Source>,
    preview: Option<file_preview::Preview>,
    generation: u64,
    pending: Option<Pending>,
    refresh_at: Option<Instant>,
    snapshot: Option<Snapshot>,
    paused: bool,
    advance: u8,
    show_earlier: bool,
    show_hidden: bool,
    auto_open: Option<AutoOpen>,
    pub(super) asked: Option<PromptDiff>,
    selected: usize,
    patch_offset: usize,
    picker: Picker,
}

#[derive(Clone, Copy)]
enum AutoOpen {
    Wide,
    Enabled,
    Disabled,
}

impl AutoOpen {
    fn read() -> Self {
        let enabled = crate::claude_config_dir()
            .and_then(|dir| dir.canonicalize().ok())
            .and_then(|dir| crate::settings::read_object(&dir.join(PREFERENCES), &dir).ok())
            .and_then(|preferences| preferences.get("autoOpen")?.as_bool());
        match enabled {
            Some(true) => Self::Enabled,
            Some(false) => Self::Disabled,
            None => Self::Wide,
        }
    }

    fn allows(self, width: u16) -> bool {
        match self {
            Self::Wide => width >= AUTOMATIC_COLUMNS,
            Self::Enabled => width >= MIN_COLUMNS,
            Self::Disabled => false,
        }
    }
}

enum Source {
    Local {
        workspace: Arc<Workspace>,
        rules: Option<Arc<PermissionRules>>,
    },
    Attached(PathBuf),
}

struct Pending {
    generation: u64,
    output: oneshot::Receiver<PendingView>,
}

#[derive(PartialEq, Eq)]
struct Files {
    title: String,
    rows: Vec<FileDiff>,
    earlier: usize,
    hidden: usize,
}

impl From<ComparisonSnapshot> for Files {
    fn from(snapshot: ComparisonSnapshot) -> Self {
        let mut rows = parse(&snapshot.patch);
        let count = rows.len();
        for file in &mut rows {
            file.test_or_generated = test_or_generated(&file.path);
        }
        let hidden = rows.iter().filter(|file| file.test_or_generated).count();
        rows.extend(parse(&snapshot.earlier));
        Self {
            title: snapshot.title,
            earlier: rows.len() - count,
            rows,
            hidden,
        }
    }
}

#[derive(Default, PartialEq, Eq)]
struct FileDiff {
    path: String,
    added: usize,
    removed: usize,
    lines: Vec<PatchLine>,
    patch: String,
    test_or_generated: bool,
}

struct PanelRows {
    files: std::ops::Range<usize>,
    hidden: Option<u16>,
    earlier: Option<u16>,
    patch: u16,
}

impl FileDiff {
    fn prompt_diff(&self) -> PromptDiff {
        PromptDiff {
            path: self.path.clone(),
            patch: self.patch.clone(),
        }
    }
}
