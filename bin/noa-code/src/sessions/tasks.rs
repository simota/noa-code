use std::path::Path;
use std::sync::Arc;

use noa_code_agent::{RecalledPrompt, TaskInput};
use noa_code_core::{Block, Message, Role};

use super::{Text, classify};
use crate::tui::QueuedDraft;

pub(crate) fn with_task_inputs<'a>(
    messages: &'a [Message],
    inputs: &'a [Option<TaskInput>],
) -> impl Iterator<Item = (&'a Message, Option<&'a TaskInput>)> {
    let mut inputs = inputs.iter();
    messages.iter().map(move |message| {
        let input = if message.has_user_input() {
            inputs.next().and_then(Option::as_ref)
        } else {
            None
        };
        (message, input)
    })
}

pub(crate) fn user_tasks(messages: &[Message], inputs: &[Option<TaskInput>]) -> Vec<String> {
    let mut tasks = Vec::new();
    each_user_task(messages, inputs, |_, text, _| tasks.push(text));
    tasks
}

pub(crate) fn first_user_task<'a>(
    messages: &'a [Message],
    inputs: &'a [Option<TaskInput>],
) -> Option<&'a str> {
    with_task_inputs(messages, inputs).find_map(|(message, input)| {
        if !message.has_user_input() {
            return None;
        }
        if let Some(input) = input {
            return Some(input.text.as_str());
        }
        message.blocks.iter().find_map(|block| {
            let Block::Text(text) = block else {
                return None;
            };
            match classify(text) {
                Text::Task { text, .. } => Some(text),
                _ => None,
            }
        })
    })
}

pub(crate) enum HistoryTranscript<'a> {
    Current(Option<&'a Path>),
    Archived(&'a Path),
}

pub(crate) fn editor_history(
    messages: &[Message],
    inputs: &[Option<TaskInput>],
    recalled: &[(usize, Vec<RecalledPrompt>)],
    source: HistoryTranscript<'_>,
) -> Vec<QueuedDraft> {
    let (transcript, archive) = match source {
        HistoryTranscript::Current(path) => (path.map(Arc::from), None),
        HistoryTranscript::Archived(path) => {
            let path: Arc<Path> = Arc::from(path);
            (Some(path.clone()), Some(path))
        }
    };
    let drafts = |records: &[RecalledPrompt]| {
        records
            .iter()
            .map(|record| QueuedDraft::from_history(record, transcript.clone()))
            .collect::<Vec<_>>()
    };
    let mut ordered: Vec<_> = recalled.iter().collect();
    ordered.sort_by_key(|(after, _)| *after);
    let mut recalled = ordered.into_iter().peekable();
    let mut entries = Vec::new();
    each_user_task(messages, inputs, |position, text, blocks| {
        while let Some((_, texts)) = recalled.next_if(|(after, _)| *after < position) {
            entries.extend(drafts(texts));
        }
        let mut draft = QueuedDraft::from_sent_prompt(text, blocks);
        if let Some(archive) = &archive {
            draft.defer_sent_images(archive.clone(), position);
        }
        entries.push(draft);
    });
    for (_, texts) in recalled {
        entries.extend(drafts(texts));
    }
    entries
}

fn each_user_task(
    messages: &[Message],
    inputs: &[Option<TaskInput>],
    mut visit: impl FnMut(usize, String, &[Block]),
) {
    let mut position = 0;
    for (message, input) in with_task_inputs(messages, inputs) {
        position += usize::from(message.has_user_input());
        if let Some(input) = input {
            visit(position, input.text.clone(), &message.blocks);
        } else if message.role == Role::User {
            for block in &message.blocks {
                if let Block::Text(text) = block
                    && let Text::Task { text, .. } = classify(text)
                {
                    visit(position, text.to_owned(), &[]);
                }
            }
            if message.has_user_input() && !message.has_user_text() {
                visit(position, "[Image attachment]".to_owned(), &[]);
            }
        }
    }
}
