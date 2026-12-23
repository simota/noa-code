use std::io;
use std::path::Path;
use std::sync::Arc;

use noa_code_core::Tool;
use noa_code_tools::{Approval, PermissionRules};
use serde_json::{Map, Value};

use super::{Board, DisplayTask, FILE, Operation, State, TaskTool};
use crate::settings::{DirectorySettings, read_project_object, update_project_object};

impl State {
    pub(super) fn shared_path(&self) -> Option<&Path> {
        self.shared.as_deref().or(self.team.as_deref())
    }

    pub(super) fn display_tasks(&self, limit: usize) -> io::Result<Vec<DisplayTask>> {
        let shared = self
            .shared_path()
            .map(|path| read_project_object(path, FILE))
            .transpose()?;
        let fields = shared.as_ref().unwrap_or(&self.local);
        let (key, title_field) = if self.legacy {
            ("todos", "content")
        } else {
            ("tasks", "subject")
        };
        let Some(rows) = fields.get(key).and_then(Value::as_array) else {
            return Ok(Vec::new());
        };
        Ok(rows
            .iter()
            .filter_map(|row| {
                let status = row["status"].as_str()?;
                let title = row[title_field].as_str()?;
                let title = if status == "in_progress" {
                    row["activeForm"]
                        .as_str()
                        .filter(|text| !text.is_empty())
                        .unwrap_or(title)
                } else {
                    title
                };
                Some(DisplayTask {
                    status: status.to_owned(),
                    title: title.to_owned(),
                })
            })
            .take(limit)
            .collect())
    }
}

impl Board {
    pub(crate) fn set_legacy(&self, legacy: bool) {
        self.0.lock().expect("task list").legacy = legacy;
    }

    pub(crate) fn share(&self, id: &str) -> io::Result<()> {
        if id.len() > 128
            || id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            || matches!(id, "." | "..")
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid task list ID",
            ));
        }
        self.0.lock().expect("task list").shared = Some(
            crate::managed_sessions::state_directory()?
                .join("task-lists")
                .join(id),
        );
        Ok(())
    }

    pub(crate) fn snapshot(&self) -> Map<String, Value> {
        let state = self.0.lock().expect("task list");
        if state.shared_path().is_some() {
            Map::new()
        } else {
            state.local.clone()
        }
    }

    pub(crate) fn restore(&self, board: Map<String, Value>) {
        self.0.lock().expect("task list").local = board;
    }

    pub(crate) fn bind_team(&self, directory: &Path) -> io::Result<()> {
        let mut state = self.0.lock().expect("task list");
        if state.shared.is_none() && !state.local.is_empty() {
            update_project_object(directory, FILE, |board| {
                if board.is_empty() {
                    board.clone_from(&state.local);
                }
                Ok(())
            })?;
        }
        state.team = Some(directory.to_owned());
        Ok(())
    }

    pub(crate) fn unbind_team(&self) {
        self.0.lock().expect("task list").team = None;
    }

    pub(crate) fn clear(&self) {
        let mut state = self.0.lock().expect("task list");
        state.local.clear();
        state.expanded = false;
    }

    pub(crate) fn expanded(&self) -> bool {
        self.0.lock().expect("task list").expanded
    }

    pub(crate) fn restore_expanded(&self, expanded: bool) {
        let mut state = self.0.lock().expect("task list");
        state.expanded = expanded && !state.display_tasks(1).is_ok_and(|items| items.is_empty());
    }

    pub(crate) fn toggle_expanded(&self) {
        let mut state = self.0.lock().expect("task list");
        state.expanded =
            !state.expanded && !state.display_tasks(1).is_ok_and(|items| items.is_empty());
    }

    pub(crate) fn visible_tasks(&self, limit: usize) -> io::Result<Vec<DisplayTask>> {
        let mut state = self.0.lock().expect("task list");
        if !state.expanded {
            return Ok(Vec::new());
        }
        let tasks = state.display_tasks(limit)?;
        state.expanded = !tasks.is_empty();
        Ok(tasks)
    }

    pub(crate) fn tools(
        &self,
        legacy: bool,
        rules: Arc<PermissionRules>,
        approve: Approval,
        directories: DirectorySettings,
        agent_type: Option<String>,
    ) -> impl Iterator<Item = Box<dyn Tool>> {
        [
            Operation::Create,
            Operation::Update,
            Operation::Get,
            Operation::List,
            Operation::Todo,
        ]
        .into_iter()
        .filter(move |op| legacy == matches!(op, Operation::Todo))
        .map(move |operation| {
            Box::new(TaskTool {
                board: self.clone(),
                operation,
                rules: rules.clone(),
                approve,
                directories: directories.clone(),
                agent_type: agent_type.clone(),
            }) as Box<dyn Tool>
        })
    }
}
