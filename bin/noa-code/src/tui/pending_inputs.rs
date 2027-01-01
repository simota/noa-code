use super::editor::{QueuedDraft, RecallLimit};
use super::task::ultrathink_keyword;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

pub(crate) type RecallRecorder = Box<dyn Fn(&[String]) -> io::Result<()> + Send + Sync>;

#[derive(Clone, Default)]
pub(crate) struct PendingInputs(Arc<Mutex<PendingInputState>>);

#[derive(Default)]
pub(super) struct PendingInputState {
    pub(super) drafts: VecDeque<QueuedDraft>,
    pub(super) sent: Vec<String>,
}

impl PendingInputState {
    pub(super) fn previews(&self) -> Vec<String> {
        self.drafts
            .iter()
            .filter_map(|draft| draft.text.trim().lines().next())
            .map(|line| super::safe_text(line).replace('\t', " "))
            .collect()
    }
}

impl PendingInputs {
    pub(super) fn lock(&self) -> MutexGuard<'_, PendingInputState> {
        self.0.lock().expect("pending inputs")
    }

    pub(crate) fn has_goal_follow_up(&self) -> bool {
        self.lock()
            .drafts
            .iter()
            .any(|draft| crate::goal::starts_turn(&draft.text))
    }

    pub(crate) fn take_message(
        &self,
        slash_commands: bool,
        ultrathink_enabled: bool,
    ) -> Option<QueuedDraft> {
        let mut inputs = self.lock();
        let draft = inputs.drafts.front()?;
        if Self::joins_running_turn(draft, slash_commands)
            && !(ultrathink_enabled && ultrathink_keyword(&draft.text))
        {
            inputs.drafts.pop_front()
        } else {
            None
        }
    }

    pub(super) fn recall(&self, empty_editor: bool, limit: &mut RecallLimit) -> Vec<QueuedDraft> {
        let mut inputs = self.lock();
        if empty_editor && inputs.drafts.len() == 1 {
            return inputs.drafts.drain(..).collect();
        }
        let (recalled, remaining) =
            std::mem::take(&mut inputs.drafts)
                .into_iter()
                .partition(|draft| {
                    crate::shell_mode::command(&draft.text).is_none() && limit.admits(Some(draft))
                });
        inputs.drafts = remaining;
        recalled.into()
    }

    pub(crate) fn can_steer(input: &str, slash_commands: bool) -> bool {
        let text = input.trim_start();
        !text.starts_with(['!', '@'])
            && !(slash_commands && text.starts_with('/'))
            && noa_code_tools::file_mentions::references(text)
                .next()
                .is_none()
    }

    pub(super) fn can_move_with_session(
        drafts: &VecDeque<QueuedDraft>,
        lead_chat: bool,
        slash_commands: bool,
    ) -> bool {
        drafts.is_empty()
            || lead_chat
                && drafts
                    .iter()
                    .all(|draft| Self::joins_running_turn(draft, slash_commands))
    }

    pub(super) fn joins_running_turn(draft: &QueuedDraft, slash_commands: bool) -> bool {
        draft.diff.is_none() && !draft.has_images() && Self::can_steer(&draft.text, slash_commands)
    }

    pub(crate) fn remember_sent(&self, text: String) {
        self.lock().sent.push(text);
    }
}

pub(crate) enum BackgroundRequest {
    Agents,
    Command(String),
}

pub(crate) const CANNOT_OPEN_AGENTS_WITH_QUEUED_INPUT: &str = "Cannot open agents while an input needs to run in the foreground. Take it back or wait for it to run.";
