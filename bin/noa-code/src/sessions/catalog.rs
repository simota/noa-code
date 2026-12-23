use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use noa_code_agent::{SavedSession, Session};
use noa_code_core::{Message, StopReason};

use super::{first_user_task, user_tasks};
use crate::tui::{MENU_DETAIL, clip_with_ellipsis, safe_text};

pub(crate) fn status(saved: &SavedSession) -> String {
    if saved.in_use {
        return "in use".into();
    }
    state(
        &saved.messages,
        saved.stop.as_ref(),
        saved.completed_report.is_some(),
    )
}

pub(crate) fn state(messages: &[Message], stop: Option<&StopReason>, reported: bool) -> String {
    if messages.is_empty() {
        return "empty".into();
    }
    match stop {
        Some(StopReason::EndTurn) if reported => "completed".into(),
        Some(StopReason::EndTurn) => "ended without a report".into(),
        Some(StopReason::Interrupted) => "interrupted".into(),
        Some(StopReason::ToolUse) => "stopped during tool calls".into(),
        Some(StopReason::MaxTokens) => "stopped at the output limit".into(),
        Some(StopReason::Refusal(_)) => "refused".into(),
        Some(StopReason::ContextExceeded) => "context full: continue with --handoff".into(),
        Some(StopReason::Continue) | None => "awaiting a model reply".into(),
        Some(StopReason::Failed(reason) | StopReason::Other(reason)) => {
            format!("stopped: {}", safe_text(reason))
        }
    }
}

pub(crate) struct Entry {
    pub(crate) path: PathBuf,
    pub(crate) saved: SavedSession,
    pub(crate) modified: Option<SystemTime>,
    pub(crate) background: bool,
}

impl Entry {
    pub(crate) fn read(path: PathBuf) -> Option<Self> {
        let saved = Session::read(&path).ok()?;
        let modified = std::fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok();
        Some(Self {
            path,
            saved,
            modified,
            background: false,
        })
    }
}

pub(crate) fn catalog(directory: &Path) -> io::Result<Vec<Entry>> {
    let mut entries = std::fs::read_dir(directory)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "jsonl")
        })
        .filter_map(Entry::read)
        .collect::<Vec<_>>();
    entries.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(entries)
}

pub(crate) fn age(modified: Option<SystemTime>, now: SystemTime) -> String {
    let Some(seconds) = modified
        .and_then(|modified| now.duration_since(modified).ok())
        .map(|elapsed| elapsed.as_secs())
    else {
        return "just now".into();
    };
    match seconds {
        0..60 => "just now".into(),
        60..3_600 => format!("{}m ago", seconds / 60),
        3_600..86_400 => format!("{}h ago", seconds / 3_600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

pub(crate) fn describe(
    number: usize,
    name: &str,
    entry: &Entry,
    now: SystemTime,
    width: usize,
) -> String {
    let tasks = user_tasks(&entry.saved.messages, &entry.saved.task_inputs);
    let config = &entry.saved.config;
    let count = match tasks.len() {
        1 => "1 task".to_owned(),
        count => format!("{count} tasks"),
    };
    let label_width = width.saturating_sub(8).max(1);
    let title = entry.saved.display_name();
    let label = safe_text(title.unwrap_or(name));
    let mut clipped = clip_with_ellipsis(&label, label_width);
    if title.is_none()
        && clipped != label
        && let Some((_, filename)) = label.rsplit_once('/')
    {
        clipped = clip_with_ellipsis(&format!("…/{filename}"), label_width);
    }
    let mut line = format!(
        "{number}  {}{}  ·  {}  ·  {}  ·  {count}  ·  {} / {}",
        clipped,
        if entry.background { "  bg" } else { "" },
        status(&entry.saved),
        age(entry.modified, now),
        safe_text(&config.provider),
        safe_text(&config.model),
    );
    if let Some(task) = tasks.last() {
        let task = task.split_whitespace().collect::<Vec<_>>().join(" ");
        let task = clip_with_ellipsis(&safe_text(&task), width.saturating_sub(14).max(20));
        line.push_str(&format!("\n   Last task: {task}"));
    }
    line
}

pub(crate) fn picker_label(
    entry: &Entry,
    show_workspace: bool,
    current: bool,
    now: SystemTime,
) -> String {
    let mut label = safe_text(
        entry
            .saved
            .display_name()
            .or_else(|| {
                entry
                    .saved
                    .context
                    .compaction
                    .as_ref()
                    .map(|summary| summary.summary())
            })
            .or_else(|| first_user_task(&entry.saved.messages, &entry.saved.task_inputs))
            .unwrap_or("Untitled session"),
    );
    label = label.split_whitespace().collect::<Vec<_>>().join(" ");
    if entry.background {
        label.push_str("  bg");
    }
    if show_workspace {
        label.push_str("  ·  ");
        label.push_str(&safe_text(&entry.saved.config.cwd.to_string_lossy()));
    }
    let tasks = match user_tasks(&entry.saved.messages, &entry.saved.task_inputs).len() {
        1 => "1 task".to_owned(),
        count => format!("{count} tasks"),
    };
    let state = picker_state(&entry.saved, current);
    for segment in state
        .into_iter()
        .map(str::to_owned)
        .chain([age(entry.modified, now), tasks])
    {
        label.push(MENU_DETAIL);
        label.push_str(&segment);
    }
    label
}

fn picker_state(saved: &SavedSession, current: bool) -> Option<&'static str> {
    if current {
        return Some("current");
    }
    if saved.in_use {
        return Some("in use");
    }
    if saved.messages.is_empty() {
        return Some("empty");
    }
    match saved.stop.as_ref() {
        Some(StopReason::EndTurn) => None,
        Some(StopReason::Interrupted) => Some("interrupted"),
        Some(StopReason::ContextExceeded) => Some("context full"),
        Some(StopReason::MaxTokens) => Some("output limit"),
        Some(StopReason::Refusal(_)) => Some("refused"),
        Some(StopReason::Failed(_) | StopReason::Other(_)) => Some("failed"),
        Some(StopReason::ToolUse) => Some("stopped in tools"),
        Some(StopReason::Continue) | None => Some("no reply"),
    }
}

pub(crate) fn list(directory: &Path) -> Result<String, String> {
    let entries = catalog(directory)
        .map_err(|error| format!("cannot list sessions in {}: {error}", directory.display()))?;
    if entries.is_empty() {
        return Ok(format!(
            "No saved JSONL sessions in {}",
            safe_text(&directory.display().to_string())
        ));
    }
    let now = SystemTime::now();
    Ok(entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let path = entry.path.strip_prefix(".").unwrap_or(&entry.path);
            describe(index + 1, &path.display().to_string(), entry, now, 100)
        })
        .collect::<Vec<_>>()
        .join("\n"))
}
