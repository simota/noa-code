use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use noa_code_agent::Interrupt;
use noa_code_tools::hooks;
use serde_json::{Value, json};
use tokio::task::JoinSet;

use super::callback::{Answer, invoke_callbacks};
use super::concurrent::{join_in_order, until_interrupted};
use super::output::{event, nonempty_string};
use super::registration::Hooks;
use super::{POST_COMPACT, PRE_COMPACT};
use crate::managed_sessions::random_session_id;
use crate::mcp::sdk::Host;
use crate::settings::DirectorySettings;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompactEvent {
    Before,
    After,
}

impl CompactEvent {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Before => PRE_COMPACT,
            Self::After => POST_COMPACT,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompactTrigger {
    Manual,
    Auto,
}

impl CompactTrigger {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Auto => "auto",
        }
    }
}

pub(crate) struct CompactSdk {
    pub hooks: Hooks,
    pub host: Host,
}

pub(crate) struct CompactionHooks {
    pub sdk: Option<CompactSdk>,
    pub directories: DirectorySettings,
    pub cwd: PathBuf,
    pub files: noa_code_tools::ContextFiles,
    pub input: Value,
    pub prompt_id: Option<String>,
}

#[derive(Default)]
pub(crate) struct CompactFeedback {
    pub instructions: Vec<String>,
    pub blockers: Vec<String>,
    pub notices: Vec<Value>,
}

impl CompactionHooks {
    pub(crate) fn handles_auto_compaction(&self) -> bool {
        self.sdk.as_ref().is_some_and(|sdk| {
            sdk.hooks
                .pre_compact
                .iter()
                .any(|callback| callback.matches(CompactTrigger::Auto.name()))
        }) || self
            .directories
            .compaction_hooks(CompactEvent::Before, CompactTrigger::Auto)
            .next()
            .is_some()
    }

    pub(crate) async fn run(
        &self,
        event: CompactEvent,
        trigger: CompactTrigger,
        detail: &str,
        interrupt: Option<&Interrupt>,
    ) -> CompactFeedback {
        if interrupt.is_some_and(Interrupt::requested) {
            return CompactFeedback::default();
        }
        let mut input = self.input.clone();
        let fields = input.as_object_mut().expect("compaction hook input");
        fields.remove("model");
        fields.remove("session_title");
        fields.remove("permission_mode");
        if let Some(prompt_id) = &self.prompt_id {
            input["prompt_id"] = json!(prompt_id);
        }
        input["hook_event_name"] = json!(event.name());
        input["trigger"] = json!(trigger.name());
        match event {
            CompactEvent::Before => {
                input["custom_instructions"] = json!((!detail.is_empty()).then_some(detail));
            }
            CompactEvent::After => input["compact_summary"] = json!(detail),
        }
        let commands = self.run_commands(event, trigger, &input);
        let (commands, mut feedback) = tokio::join!(
            async {
                until_interrupted(interrupt, commands)
                    .await
                    .unwrap_or_default()
            },
            async {
                match &self.sdk {
                    Some(sdk) => sdk.run(event, trigger, &input, interrupt).await,
                    None => CompactFeedback::default(),
                }
            },
        );
        for output in commands {
            match output {
                Ok(Some(hooks::PreCompactOutput::Instructions(note))) => {
                    feedback.instructions.push(note)
                }
                Ok(Some(hooks::PreCompactOutput::Blocked(reason))) => {
                    feedback.blockers.push(compact_blocker("command", &reason));
                }
                Ok(None) => (),
                Err(error) if event == CompactEvent::Before => feedback.notices.push(self::event(
                    "warning",
                    format!("{PRE_COMPACT} command failed: {error}"),
                )),
                Err(_) => (),
            }
        }
        feedback
    }

    async fn run_commands(
        &self,
        event: CompactEvent,
        trigger: CompactTrigger,
        input: &Value,
    ) -> Vec<io::Result<Option<hooks::PreCompactOutput>>> {
        let mut commands = self.directories.compaction_hooks(event, trigger).peekable();
        if commands.peek().is_none() {
            return Vec::new();
        }
        let input = Arc::<str>::from(format!("{input}\n"));
        let mut tasks = JoinSet::new();
        for (index, command) in commands.enumerate() {
            let cwd = self.cwd.clone();
            let input = input.clone();
            tasks.spawn(async move {
                let output = match event {
                    CompactEvent::Before => command.pre_compact(&cwd, input.as_bytes()).await,
                    CompactEvent::After => command.run(&cwd, input.as_bytes()).await.map(|_| None),
                };
                (index, output)
            });
        }
        join_in_order(tasks).await
    }
}

impl CompactSdk {
    pub(super) async fn run(
        &self,
        event: CompactEvent,
        trigger: CompactTrigger,
        input: &Value,
        interrupt: Option<&Interrupt>,
    ) -> CompactFeedback {
        let callbacks = match event {
            CompactEvent::Before => &self.hooks.pre_compact,
            CompactEvent::After => &self.hooks.post_compact,
        };
        let callbacks = callbacks
            .iter()
            .filter(|callback| callback.matches(trigger.name()));
        let mut feedback = CompactFeedback::default();
        let Ok(tool_use_id) = random_session_id() else {
            return feedback;
        };
        let Ok(Some(answers)) =
            invoke_callbacks(callbacks, &self.host, input, Some(&tool_use_id), interrupt).await
        else {
            return feedback;
        };
        if event == CompactEvent::Before {
            for (callback, answer) in answers {
                match answer {
                    Answer::Output(output) => {
                        if output["async"] != true && output["decision"] == "block" {
                            feedback.blockers.push(compact_blocker(
                                "callback",
                                nonempty_string(&output["systemMessage"]).unwrap_or(""),
                            ));
                        }
                    }
                    Answer::Failed => {
                        let (notice, detail) = callback.failure(PRE_COMPACT);
                        if callback.block_on_failure {
                            feedback.blockers.push(compact_blocker("callback", &detail));
                        }
                        feedback.notices.push(notice);
                    }
                    Answer::TimedOut => {
                        let detail = format!(
                            "Hook callback {} timed out after {}ms",
                            callback.id,
                            callback.timeout.as_millis()
                        );
                        if callback.block_on_failure {
                            feedback.blockers.push(compact_blocker("callback", &detail));
                        }
                        feedback
                            .notices
                            .push(self::event("warning", format!("{PRE_COMPACT}: {detail}")));
                    }
                }
            }
        }
        feedback
    }
}

fn compact_blocker(handler: &str, reason: &str) -> String {
    if reason.is_empty() {
        format!("[{handler}]")
    } else {
        let limit = reason
            .char_indices()
            .nth(10_000)
            .map_or(reason.len(), |(end, _)| end);
        format!("[{handler}]: {}", &reason[..limit])
    }
}
