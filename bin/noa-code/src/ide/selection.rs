use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use super::{CONTEXT_END, CONTEXT_START, MAX_SELECTION_BYTES, Session};

pub(crate) struct Selection {
    pub(super) path: PathBuf,
    pub(super) text: String,
    pub(super) first_line: Option<u64>,
    pub(super) last_line: Option<u64>,
}

#[derive(Clone, Default)]
pub(crate) enum PromptSelection {
    #[default]
    Current,
    Submitted(Option<Arc<Selection>>),
}

impl PromptSelection {
    pub(crate) fn submit(&mut self, session: Option<&Session>) -> usize {
        if matches!(self, Self::Current) {
            *self = Self::Submitted(session.and_then(Session::selection));
            self.bytes()
        } else {
            0
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        match self {
            Self::Submitted(Some(selection)) => {
                selection.text.len() + selection.path.as_os_str().len()
            }
            _ => 0,
        }
    }
}

pub(crate) struct CarriedPrompt {
    pub(crate) text: String,
    pub(crate) selection: PromptSelection,
}

impl CarriedPrompt {
    pub(crate) fn record(&self) -> Value {
        if let PromptSelection::Submitted(Some(selection)) = &self.selection {
            json!({
                "text":self.text,
                "selection":{
                    "filePath":selection.path,
                    "text":selection.text,
                    "start":{"line":selection.first_line.map(|line| line - 1)},
                    "end":{"line":selection.last_line.map(|line| line - 1)},
                }
            })
        } else {
            json!(self.text)
        }
    }

    pub(crate) fn from_record(record: &Value) -> io::Result<Self> {
        if let Some(text) = record.as_str() {
            return Ok(Self {
                text: text.to_owned(),
                selection: PromptSelection::Submitted(None),
            });
        }
        let text = record["text"]
            .as_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid queued prompt"))?;
        let selection = Selection::from_notice(&record["selection"]).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "Invalid queued IDE selection")
        })?;
        Ok(Self {
            text: text.to_owned(),
            selection: PromptSelection::Submitted(Some(Arc::new(selection))),
        })
    }
}

impl Selection {
    pub(super) fn from_notice(value: &Value) -> Option<Self> {
        let path = PathBuf::from(value["filePath"].as_str()?);
        if !path.is_absolute() {
            return None;
        }
        let range = value.get("selection").unwrap_or(value);
        let text = if range["isEmpty"] == true {
            ""
        } else {
            value["text"].as_str().unwrap_or_default()
        };
        let end = text.floor_char_boundary(MAX_SELECTION_BYTES.min(text.len()));
        let line = |key| range[key]["line"].as_u64()?.checked_add(1);
        let first_line = line("start");
        let last_line = line("end").and_then(|last| {
            if let Some(first) = first_line {
                if last < first {
                    return None;
                }
                if last > first && range["end"]["character"].as_u64() == Some(0) {
                    return Some(last - 1);
                }
            }
            Some(last)
        });
        Some(Self {
            path,
            text: text[..end].to_owned(),
            first_line,
            last_line,
        })
    }

    pub(super) fn context(&self, cwd: &Path) -> String {
        let path = self.path.strip_prefix(cwd).unwrap_or(&self.path);
        let content = if self.text.is_empty() {
            json!({"path":path.to_string_lossy()})
        } else {
            json!({
                "path":path.to_string_lossy(),
                "start_line":self.first_line,
                "end_line":self.last_line,
                "selected_text": self.text,
            })
        };
        let content = content
            .to_string()
            .replace('<', "\\u003c")
            .replace('>', "\\u003e");
        format!("{CONTEXT_START}{content}{CONTEXT_END}")
    }
}

pub(crate) fn context_notice(context: &str) -> Option<String> {
    let object = context
        .strip_prefix(CONTEXT_START)?
        .strip_suffix(CONTEXT_END)?;
    let value: Value = serde_json::from_str(object).ok()?;
    let path = value["path"].as_str()?.replace(['\r', '\n', '\t'], " ");
    if !value["selected_text"]
        .as_str()
        .is_some_and(|text| !text.is_empty())
    {
        return Some(format!("Open file {path}"));
    }
    let lines = value["end_line"]
        .as_u64()
        .zip(value["start_line"].as_u64())
        .and_then(|(last, first)| last.checked_sub(first)?.checked_add(1));
    Some(match lines {
        Some(1) => format!("Selected 1 line from {path}"),
        Some(lines) => format!("Selected {lines} lines from {path}"),
        None => format!("Selected text from {path}"),
    })
}
