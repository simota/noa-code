use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use noa_code_core::ToolOutput;
use serde_json::{Map, Value};

mod board;
mod changes;
mod operation;
mod store;
#[cfg(test)]
mod tests;
mod tool;

use operation::Operation;
use tool::TaskTool;

const FILE: &str = "tasks.json";
const STATUSES: [&str; 3] = ["pending", "in_progress", "completed"];
pub(crate) const NAMES: [&str; 5] = [
    "TaskCreate",
    "TaskUpdate",
    "TaskGet",
    "TaskList",
    "TodoWrite",
];

pub(crate) fn supported_model(model: &str) -> bool {
    let model = crate::settings::canonical_id(model);
    if model.starts_with("claude-3-") {
        return true;
    }
    [("opus", 7), ("sonnet", 6), ("haiku", 5)]
        .into_iter()
        .any(|(family, ceiling)| {
            model
                .strip_prefix(&format!("claude-{family}-4"))
                .is_some_and(|suffix| {
                    suffix.is_empty()
                        || suffix
                            .strip_prefix('-')
                            .and_then(|minor| minor.parse::<u8>().ok())
                            .is_some_and(|minor| minor <= ceiling)
                })
        })
}

#[derive(Clone, Default)]
pub(crate) struct Board(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    local: Map<String, Value>,
    shared: Option<PathBuf>,
    team: Option<PathBuf>,
    expanded: bool,
    legacy: bool,
}

pub(crate) struct DisplayTask {
    pub(crate) status: String,
    pub(crate) title: String,
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn board_result(result: io::Result<ToolOutput>) -> ToolOutput {
    result.unwrap_or_else(|error| {
        if error.kind() == io::ErrorKind::WouldBlock {
            ToolOutput::error(
                "The shared task list is busy. Read the task list again before retrying.",
            )
        } else {
            ToolOutput::error(format!("Task list: {error}"))
        }
    })
}
