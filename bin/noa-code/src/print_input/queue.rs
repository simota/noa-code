use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use noa_code_agent::{Interrupt, RecalledClipboard, RecalledPrompt};
use serde_json::{Value, json};

use super::{MAX_FRAME_BYTES, Stream, UserInput};
use crate::background_tasks::Tasks;
use crate::managed_sessions::parse_session_id;
use crate::print_output::value_control_response;
use crate::settings::DirectorySettings;
use crate::shell_mode::BackgroundKey;
use crate::tui::RecallLimit;

#[derive(Default)]
pub(super) struct QueuedInputs {
    pub(super) entries: VecDeque<UserInput>,
    pub(super) bytes: usize,
}

impl QueuedInputs {
    pub(super) fn pop_front(&mut self) -> Option<UserInput> {
        let input = self.entries.pop_front()?;
        self.bytes -= input.bytes;
        Some(input)
    }
}

#[derive(Clone)]
pub(crate) struct TurnQueue {
    inputs: Arc<Mutex<QueuedInputs>>,
    slash_commands: bool,
    sdk_prompt_hooks: bool,
    directories: DirectorySettings,
    shell: Option<BackgroundKey>,
}

impl TurnQueue {
    pub(crate) fn has_goal_follow_up(&self) -> bool {
        self.inputs
            .lock()
            .expect("queued inputs")
            .entries
            .iter()
            .any(|input| !input.blocks.is_empty() || crate::goal::starts_turn(&input.text))
    }

    fn can_steer(&self, inputs: &QueuedInputs) -> bool {
        !self.sdk_prompt_hooks
            && !self.directories.has_prompt_hooks()
            && inputs.entries.front().is_some_and(|input| {
                input.bound_command.is_none()
                    && input.diff.is_none()
                    && input.uuid.is_none()
                    && input.content.is_string()
                    && !input.text.is_empty()
                    && crate::tui::PendingInputs::can_steer(&input.text, self.slash_commands)
            })
    }

    pub(crate) fn take_message(&self) -> Option<(String, crate::ide::PromptSelection)> {
        let mut inputs = self.inputs.lock().expect("queued inputs");
        if self.can_steer(&inputs) {
            inputs
                .pop_front()
                .map(|input| (input.text, input.ide_selection))
        } else {
            None
        }
    }

    fn move_running_work(&self, tasks: Option<&Tasks>) -> bool {
        if !self.can_steer(&self.inputs.lock().expect("queued inputs")) {
            return false;
        }
        let agents = tasks.is_some_and(Tasks::promote_foreground_agents);
        let shell = self.shell.as_ref().is_some_and(BackgroundKey::request);
        agents || shell
    }
}

impl Stream {
    pub(crate) fn configure_turn_queue(
        &mut self,
        slash_commands: bool,
        directories: DirectorySettings,
        shell: Option<BackgroundKey>,
    ) -> Option<TurnQueue> {
        self.turn_queue = self.background_input.is_some().then(|| TurnQueue {
            inputs: Arc::clone(&self.inputs),
            slash_commands,
            sdk_prompt_hooks: self.hooks.has_prompt(),
            directories,
            shell,
        });
        self.turn_queue.clone()
    }

    pub(super) fn queue_input(&mut self, mut input: UserInput) -> io::Result<()> {
        input.bytes += input.ide_selection.submit(self.ide.as_ref());
        let mut inputs = self.inputs.lock().expect("queued inputs");
        if inputs.bytes > MAX_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Too much queued user input while waiting for the SDK host",
            ));
        }
        inputs.bytes += input.bytes;
        inputs.entries.push_back(input);
        Ok(())
    }

    pub(super) fn send_now(&self, turn: Option<&TurnQueue>, interrupt: &Interrupt) {
        if !turn.is_some_and(|turn| turn.move_running_work(self.background.as_ref())) {
            interrupt.request();
        }
    }

    pub(super) fn recall_queued_input(
        &mut self,
        writer: &mut impl Write,
        id: &str,
        empty_editor: bool,
        clipboard_references: bool,
        mut limit: RecallLimit,
    ) -> io::Result<()> {
        let mut inputs = self.inputs.lock().expect("queued inputs");
        let can_recall_shell = empty_editor && inputs.entries.len() == 1;
        let clipboard_source = |input: &UserInput| {
            clipboard_references
                .then(|| {
                    input
                        .clipboard
                        .as_ref()
                        .and_then(|clipboard| clipboard.source)
                })
                .flatten()
        };
        let recallable = |input: &UserInput| {
            input.bound_command.is_none()
                && (clipboard_source(input).is_some()
                    || input.content.is_string()
                        && (can_recall_shell || crate::shell_mode::command(&input.text).is_none()))
        };
        let recalled = inputs
            .entries
            .iter()
            .filter(|input| recallable(input))
            .take_while(|input| {
                limit.admits(input.clipboard.as_deref().map(|clipboard| &clipboard.draft))
            })
            .collect::<Vec<_>>();
        let mut remaining = recalled.len();
        let diff = inputs
            .entries
            .iter()
            .filter(|input| recallable(input))
            .take(remaining)
            .filter(|input| input.diff.is_some())
            .last()
            .and_then(|input| input.diff.clone())
            .filter(|_| {
                self.workspace
                    .as_ref()
                    .is_none_or(|workspace| !workspace.rules.has_read_restrictions())
            });
        if let Some(record) = &self.recall_recorder {
            let run = self
                .background_input
                .as_deref()
                .and_then(Path::parent)
                .and_then(crate::background_sessions::run_generation)
                .and_then(|run| parse_session_id(run).ok());
            let entries: Vec<_> = recalled
                .iter()
                .map(|input| RecalledPrompt {
                    text: input.text.clone(),
                    clipboard: clipboard_source(input).map(|source| RecalledClipboard {
                        run: run.clone(),
                        offset: source.offset,
                        length: source.length,
                    }),
                })
                .collect();
            if let Err(error) = record(&entries) {
                return value_control_response(
                    writer,
                    id,
                    Err(format!("Cannot save recalled prompts: {error}")),
                );
            }
        }
        let mut response = json!({"recalled": recalled.iter().map(|input| {
            clipboard_source(input).map_or_else(|| json!(input.text), |source| source.value(&input.text))
        }).collect::<Vec<_>>()});
        if let Some(diff) = diff {
            response["recalledDiff"] = diff.value();
        }
        if limit.reached() {
            response["imageLimitReached"] = json!(true);
        }
        value_control_response(writer, id, Ok(response))?;
        let mut bytes = 0;
        inputs.entries.retain(|input| {
            if remaining != 0 && recallable(input) {
                remaining -= 1;
                bytes += input.bytes;
                false
            } else {
                true
            }
        });
        inputs.bytes -= bytes;
        Ok(())
    }

    pub(crate) fn queue_initial_message(
        &mut self,
        text: String,
        ide_selection: crate::ide::PromptSelection,
    ) {
        self.prepend_input(UserInput {
            content: Value::String(text.clone()),
            bytes: text.len() + ide_selection.bytes(),
            text,
            blocks: Vec::new(),
            uuid: None,
            send_now: false,
            bound_command: None,
            diff: None,
            clipboard: None,
            ide_selection,
        });
    }

    pub(crate) fn queue_read_input(
        &mut self,
        mut task: crate::tui::Task,
        uuid: Option<String>,
        content: Value,
    ) {
        let diff = task.prompt_diff.take().map(|diff| *diff);
        let clipboard = task.clipboard.take();
        let ide_selection = task.ide_selection();
        let (text, blocks, bound_command) = task.into_stream_prompt();
        let bytes = clipboard
            .as_ref()
            .and_then(|clipboard| clipboard.source)
            .map_or_else(
                || {
                    content.to_string().len()
                        + diff
                            .as_ref()
                            .map_or(0, |diff| diff.value().to_string().len())
                },
                |source| source.length.saturating_sub(1),
            );
        self.prepend_input(UserInput {
            text,
            blocks,
            uuid,
            content,
            bytes: bytes + ide_selection.bytes(),
            send_now: false,
            bound_command,
            diff,
            clipboard,
            ide_selection,
        });
    }

    fn prepend_input(&mut self, input: UserInput) {
        let mut inputs = self.inputs.lock().expect("queued inputs");
        inputs.bytes += input.bytes;
        inputs.entries.push_front(input);
    }
}
