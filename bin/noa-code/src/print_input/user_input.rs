use noa_code_core::Block;
use serde_json::Value;

use super::frames::FrameLocation;

pub(crate) struct UserInput {
    pub(crate) text: String,
    pub(crate) blocks: Vec<Block>,
    pub(crate) content: Value,
    pub(crate) uuid: Option<String>,
    pub(super) bytes: usize,
    pub(super) send_now: bool,
    pub(super) bound_command: Option<BoundCommand>,
    pub(super) diff: Option<crate::review::PromptDiff>,
    pub(super) clipboard: Option<Box<ClipboardInput>>,
    pub(super) ide_selection: crate::ide::PromptSelection,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoundCommand {
    Pending,
    Builtin,
    Skill,
    Mcp,
}

impl UserInput {
    pub(crate) fn into_task(self) -> (crate::tui::Task, (Option<String>, Value)) {
        let mut task = crate::tui::Task::from_user(self.text).with_input_blocks(self.blocks);
        task.bound_command = self.bound_command;
        task.prompt_diff = self.diff.map(Box::new);
        task.clipboard = self.clipboard;
        task.set_ide_selection(self.ide_selection);
        (task, (self.uuid, self.content))
    }
}

pub(crate) struct ClipboardInput {
    pub(crate) draft: crate::tui::QueuedDraft,
    pub(super) source: Option<FrameLocation>,
}

impl ClipboardInput {
    pub(crate) fn local(draft: crate::tui::QueuedDraft) -> Self {
        Self {
            draft,
            source: None,
        }
    }
}
