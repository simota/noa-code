use std::io::{self, BufReader};
use std::path::Path;

use noa_code_core::Message;
use serde_json::Value;

mod catalog;
mod checkpoints;
mod conversation_state;
mod export;
mod resume;
mod tasks;
#[cfg(test)]
mod tests;
mod text;
mod transcript;

pub(crate) use catalog::picker_label;
pub(crate) use catalog::{Entry, age, catalog, describe, list, state, status};
pub(crate) use checkpoints::{checkpoint_head, copy_with_checkpoints};
pub(crate) use conversation_state::ConversationState;
pub(crate) use export::{export, write_private};
pub(crate) use resume::{RESUME_HINT_COMMAND, resume_command, resume_hint};
pub(crate) use tasks::user_tasks;
pub(crate) use tasks::{HistoryTranscript, editor_history, first_user_task, with_task_inputs};
pub(crate) use text::{Text, agent_message, classify};
pub(crate) use transcript::transcript;
pub(crate) use transcript::{saved_transcript, shorten};

pub(crate) fn load_eval_history(path: &Path) -> io::Result<Vec<Message>> {
    let path = path.canonicalize()?;
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let (source, _) =
        noa_code_tools::PermissionRules::default().open_workspace_file(parent, &path, &[])?;
    let messages: Vec<Value> = serde_json::from_reader(BufReader::new(source))?;
    messages
        .into_iter()
        .map(noa_code_agent::model_wire::decode_message)
        .collect()
}
