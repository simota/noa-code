use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use noa_code_tools::{PermissionRules, mcp};
use serde_json::Value;

use super::{MAX_PENDING_MENTIONS, Selection, wire};

pub(super) struct Connected {
    pub(super) name: String,
    pub(super) port: u16,
    pub(super) state: Arc<EditorState>,
    pub(super) control: mcp::ConnectionControl,
    pub(super) diagnostics: Option<mcp::McpTool>,
    pub(super) notebook: Option<mcp::McpTool>,
    pub(super) open_diff: bool,
    pub(super) close_tab: bool,
}

impl Drop for Connected {
    fn drop(&mut self) {
        self.control.disconnect();
    }
}

#[derive(Default)]
pub(super) struct EditorState {
    inner: RwLock<EditorSnapshot>,
}

#[derive(Default)]
struct EditorSnapshot {
    channel: Option<wire::EditorChannel>,
    selection: Option<Arc<Selection>>,
    mentions: VecDeque<Mention>,
}

pub(super) struct Mention {
    path: PathBuf,
    lines: Option<(usize, usize)>,
}

impl Mention {
    fn from_notice(value: &Value) -> Option<Self> {
        let raw_path = value["filePath"].as_str()?;
        let path = Path::new(raw_path);
        if !path.is_absolute() || raw_path.len() > 4096 || raw_path.chars().any(char::is_control) {
            return None;
        }
        let line = |value: &Value| usize::try_from(value.as_u64()?).ok()?.checked_add(1);
        let lines = match (&value["lineStart"], &value["lineEnd"]) {
            (Value::Null, Value::Null) => None,
            (start, end) => {
                let first = line(start)?;
                let last = if end.is_null() { first } else { line(end)? };
                (first <= last).then_some(())?;
                Some((first, last))
            }
        };
        Some(Self {
            path: path.to_owned(),
            lines,
        })
    }

    pub(super) fn reference(self, cwd: &Path, rules: &PermissionRules) -> Option<String> {
        let (_, path) = rules.open_workspace_file(cwd, &self.path, &[]).ok()?;
        let path = path.strip_prefix(cwd).unwrap_or(&path).to_str()?;
        let reference = match self.lines {
            Some((first, last)) => {
                noa_code_tools::file_mentions::format_line_reference(path, first, last)
            }
            None => noa_code_tools::file_mentions::format_completion(path),
        };
        Some(reference)
    }
}

impl EditorState {
    pub(super) fn live(&self) -> bool {
        self.inner
            .read()
            .expect("IDE editor state")
            .channel
            .is_some()
    }

    pub(super) fn selection(&self) -> Option<Arc<Selection>> {
        self.inner
            .read()
            .expect("IDE editor state")
            .selection
            .clone()
    }

    pub(super) fn channel(&self) -> Option<wire::EditorChannel> {
        self.inner.read().expect("IDE editor state").channel.clone()
    }

    pub(super) fn start(&self, channel: wire::EditorChannel) {
        *self.inner.write().expect("IDE editor state") = EditorSnapshot {
            channel: Some(channel),
            ..EditorSnapshot::default()
        };
    }

    pub(super) fn close(&self) {
        *self.inner.write().expect("IDE editor state") = EditorSnapshot::default();
    }

    pub(super) fn update(&self, selection: Option<Selection>) {
        self.inner.write().expect("IDE editor state").selection = selection.map(Arc::new);
    }

    pub(super) fn mention(&self, params: &Value) {
        if let Some(mention) = Mention::from_notice(params) {
            let mut state = self.inner.write().expect("IDE editor state");
            if state.mentions.len() == MAX_PENDING_MENTIONS {
                state.mentions.pop_front();
            }
            state.mentions.push_back(mention);
        }
    }

    pub(super) fn take_mentions(&self) -> VecDeque<Mention> {
        std::mem::take(&mut self.inner.write().expect("IDE editor state").mentions)
    }
}
