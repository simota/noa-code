use std::io;

use noa_code_core::Message;
use serde_json::Value;

use super::{Checkpoint, JournalToolBatch, Storage};
use crate::{
    SessionJournal,
    session::{TaskInput, invalid, rewind_prompt_index},
};

pub(super) struct Rewind {
    before: usize,
    pub(super) messages: Vec<Message>,
    pub(super) inputs: Vec<Option<TaskInput>>,
    pub(super) checkpoints: Vec<Checkpoint>,
}

impl Rewind {
    pub(super) fn continue_with(&self, input: Value) -> Value {
        let mut record = serde_json::json!({"conversation_rewind": self.before});
        let checkpoints = self.checkpoints.iter().map(Checkpoint::encode);
        record["continuation"] = Value::Array(checkpoints.chain(std::iter::once(input)).collect());
        record
    }
}

impl SessionJournal {
    pub fn rewind(&mut self, messages: &mut Vec<Message>, before: usize) -> io::Result<()> {
        let prompt = self.rewind_prompt(messages, before)?;
        let checkpoint = &self.prompt_contexts[prompt];
        self.pending_rewind = match &mut self.storage {
            Storage::Memory(_) => {
                let mut removed = messages.split_off(before);
                let mut inputs = self.task_inputs.split_off(prompt);
                if let Some(mut previous) = self.pending_rewind.take() {
                    removed.append(&mut previous.messages);
                    inputs.append(&mut previous.inputs);
                }
                Some(Rewind {
                    before,
                    messages: removed,
                    inputs,
                    checkpoints: Vec::new(),
                })
            }
            Storage::File(..) => Some(Rewind {
                before,
                messages: Vec::new(),
                inputs: Vec::new(),
                checkpoints: Vec::new(),
            }),
            Storage::Detached { archived, .. } => {
                archived.extend(messages.drain(before..));
                None
            }
        };
        messages.truncate(before);
        self.context.truncate_message_metadata(messages);
        self.task_inputs.truncate(prompt);
        {
            let mut history = self.prompt_history.lock().expect("prompt history");
            history.after = prompt;
            history.recalled.retain(|(after, _)| *after <= prompt);
            history.turn_effort_update = None;
        }
        self.context.turn_effort = None;
        self.context.turn_model = None;
        checkpoint.restore(&mut self.context);
        self.prompt_contexts.truncate(prompt);
        self.review_baseline = None;
        self.next_task = None;
        self.next_turn_model = None;
        Ok(())
    }

    pub fn rewind_prompt(&self, messages: &[Message], before: usize) -> io::Result<usize> {
        if !matches!(self.tool_batch, JournalToolBatch::Inactive) {
            return Err(io::Error::other(
                "cannot rewind while tool results are pending",
            ));
        }
        let prompt = rewind_prompt_index(messages, before)?;
        self.prompt_contexts
            .get(prompt)
            .ok_or_else(|| invalid("missing context for the selected prompt"))?;
        Ok(prompt)
    }
}
