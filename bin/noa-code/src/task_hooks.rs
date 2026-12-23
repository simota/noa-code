use std::path::Path;

use noa_code_tools::{ClaudePermissionMode, PermissionRules};
use serde_json::{Value, json};
use tokio::task::JoinSet;

use crate::{background_tasks, sdk_hooks, settings::DirectorySettings, tui};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Event {
    Created,
    Completed,
}

impl Event {
    pub(crate) const ALL: [Self; 2] = [Self::Created, Self::Completed];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Created => "TaskCreated",
            Self::Completed => "TaskCompleted",
        }
    }

    pub(crate) fn block_reason(self, output: &Value) -> Option<String> {
        (output["async"] != true && output["decision"] == "block").then(|| {
            output["reason"]
                .as_str()
                .filter(|text| !text.trim().is_empty())
                .map_or_else(
                    || format!("{} hook blocked the task.", self.name()),
                    str::to_owned,
                )
        })
    }
}

pub(crate) struct Context<'a> {
    pub directories: &'a DirectorySettings,
    pub rules: &'a PermissionRules,
    pub cwd: &'a Path,
    pub agent_type: Option<&'a str>,
    pub sdk: Option<sdk_hooks::TaskCallbacks>,
}

impl Context<'_> {
    fn directories(&self) -> &DirectorySettings {
        self.sdk
            .as_ref()
            .map_or(self.directories, sdk_hooks::TaskCallbacks::directories)
    }

    pub fn handles(&self, event: Event) -> bool {
        self.directories().task_hooks(event).next().is_some()
            || !self.directories().hooks_disabled()
                && self.sdk.as_ref().is_some_and(|sdk| sdk.handles(event))
    }

    pub async fn check(&self, event: Event, task: &Value) -> Result<(), String> {
        let mut input = self.sdk.as_ref().map_or_else(
            || {
                let mut input = self.directories.start_input(self.cwd);
                input["hook_event_name"] = json!(event.name());
                input["permission_mode"] = json!(
                    self.rules
                        .active_mode()
                        .unwrap_or(ClaudePermissionMode::Manual)
                        .name()
                );
                if let Some(id) = background_tasks::current_subagent_id() {
                    input["agent_id"] = json!(id);
                } else if let Some(agent_type) = self.agent_type {
                    input["agent_type"] = json!(agent_type);
                }
                input
            },
            |sdk| sdk.input(event),
        );
        input["task_id"] = task["id"].clone();
        input["task_subject"] = task["subject"].clone();
        if let Some(description) = task.get("description") {
            input["task_description"] = description.clone();
        }
        let sdk = async {
            if !self.directories().hooks_disabled()
                && let Some(sdk) = self.sdk.as_ref().filter(|sdk| sdk.handles(event))
            {
                sdk.check(event, &input).await
            } else {
                Ok(())
            }
        };
        let (commands, sdk) = tokio::join!(self.commands(event, &input), sdk);
        commands.and(sdk)
    }

    async fn commands(&self, event: Event, input: &Value) -> Result<(), String> {
        let input = std::sync::Arc::<str>::from(format!("{input}\n"));
        let mut pending = JoinSet::new();
        for (index, command) in self.directories().task_hooks(event).enumerate() {
            let input = input.clone();
            let cwd = self.cwd.to_owned();
            pending.spawn(async move { (index, command.task_event(&cwd, input.as_bytes()).await) });
        }
        let mut blocks = Vec::new();
        while let Some(result) = pending.join_next().await {
            match result {
                Ok((index, Ok(output))) => {
                    if let Some(message) = output["systemMessage"]
                        .as_str()
                        .filter(|_| output["async"] != true)
                    {
                        eprintln!("{} hook: {}", event.name(), tui::safe_text(message));
                    }
                    if let Some(message) = event.block_reason(&output) {
                        blocks.push((index, message));
                    }
                }
                Ok((_, Err(error))) => eprintln!(
                    "{} hook: {}",
                    event.name(),
                    tui::safe_text(&error.to_string())
                ),
                Err(error) => eprintln!(
                    "{} hook: {}",
                    event.name(),
                    tui::safe_text(&error.to_string())
                ),
            }
        }
        blocks
            .into_iter()
            .min_by_key(|(index, _)| *index)
            .map_or(Ok(()), |(_, message)| Err(message))
    }
}
