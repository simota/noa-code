use noa_code_agent::Interrupt;
use serde_json::Value;

use super::callback::{Answer, Callback};
use super::output::{event, nonempty_string};
use super::tool_hooks::ToolHooks;
use crate::settings::DirectorySettings;
use crate::task_hooks::Event as TaskEvent;

#[derive(Clone)]
pub(crate) struct TaskCallbacks {
    pub(super) hooks: ToolHooks,
    pub(super) tool_use_id: String,
    pub(super) interrupt: Option<Interrupt>,
}

impl TaskCallbacks {
    pub(crate) fn directories(&self) -> &DirectorySettings {
        &self.hooks.directories
    }

    fn callbacks(&self, event: TaskEvent) -> &[Callback] {
        match event {
            TaskEvent::Created => &self.hooks.hooks.task_created,
            TaskEvent::Completed => &self.hooks.hooks.task_completed,
        }
    }

    pub(crate) fn handles(&self, event: TaskEvent) -> bool {
        !self.callbacks(event).is_empty()
    }

    pub(crate) fn input(&self, event: TaskEvent) -> Value {
        self.hooks.base_input(event.name())
    }

    pub(crate) async fn check(&self, task_event: TaskEvent, input: &Value) -> Result<(), String> {
        let callbacks = self.callbacks(task_event);
        let name = task_event.name();
        let answers = self
            .hooks
            .invoke_sdk_callbacks(
                callbacks.iter(),
                input,
                Some(&self.tool_use_id),
                self.interrupt.as_ref(),
            )
            .await;
        let answers = match answers {
            Ok(Some(answers)) => answers,
            Ok(None) => return Err(format!("{name} hook was interrupted.")),
            Err(error) => {
                let detail = format!("{name} could not collect hook results: {error}");
                self.hooks.emit_notice(event("warning", detail.clone()));
                return if callbacks.iter().any(|callback| callback.block_on_failure) {
                    Err(detail)
                } else {
                    Ok(())
                };
            }
        };
        let mut blocked = None;
        for (callback, answer) in answers {
            let reason = match answer {
                Answer::Output(output) => {
                    if let Some(message) = nonempty_string(&output["systemMessage"])
                        .filter(|_| output["async"] != true)
                    {
                        self.hooks
                            .emit_notice(event("notice", format!("{name} says: {message}")));
                    }
                    task_event.block_reason(&output)
                }
                Answer::Failed => {
                    let (notice, detail) = callback.failure(name);
                    self.hooks.emit_notice(notice);
                    callback.block_on_failure.then_some(detail)
                }
                Answer::TimedOut => {
                    let detail = format!(
                        "{name} hook callback timed out after {}ms",
                        callback.timeout.as_millis()
                    );
                    self.hooks.emit_notice(event("warning", detail));
                    None
                }
            };
            blocked = blocked.or(reason);
        }
        blocked.map_or(Ok(()), Err)
    }
}
