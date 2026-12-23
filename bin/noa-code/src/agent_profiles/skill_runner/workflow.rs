use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noa_code_agent::{DelegatedTask, Interrupt, Outcome};
use noa_code_core::{ModelError, Role, ToolOutput};
use serde_json::Value;

use crate::sdk_hooks;

use super::super::SESSION_USAGE;
use super::super::delegator::{AgentRun, Delegator};
use super::SkillRunner;

#[derive(Default)]
pub(in crate::agent_profiles) struct WorkflowAgentState {
    stagger: Option<crate::workflows::StaggerRole>,
    pub(in crate::agent_profiles) tokens: u64,
    tool_calls: Vec<crate::workflows::runtime::AgentToolCall>,
    pub(in crate::agent_profiles) answer: Option<Value>,
    pub(in crate::agent_profiles) reply: Option<String>,
    failed_validations: usize,
    last_validation_error: Option<String>,
    pub(in crate::agent_profiles) error: Option<String>,
}

#[derive(Clone)]
pub(in crate::agent_profiles) struct WorkflowLink {
    state: Arc<Mutex<WorkflowAgentState>>,
    pub(in crate::agent_profiles) tools: Option<Vec<String>>,
    pub(in crate::agent_profiles) schema: Option<Value>,
    pub(in crate::agent_profiles) stall: Option<Duration>,
    schema_attempts: usize,
}

impl WorkflowLink {
    pub(in crate::agent_profiles) fn state(&self) -> std::sync::MutexGuard<'_, WorkflowAgentState> {
        self.state.lock().expect("workflow agent state")
    }

    pub(in crate::agent_profiles) fn record_outcome(&self, outcome: &Result<Outcome, ModelError>) {
        let mut state = self.state();
        match outcome {
            Ok(outcome) => {
                state.reply = outcome
                    .messages
                    .iter()
                    .rev()
                    .find(|message| message.role == Role::Assistant)
                    .map(|message| noa_code_agent::response_text(&message.blocks));
            }
            Err(error) => state.error = Some(error.to_string()),
        }
    }

    pub(in crate::agent_profiles) fn responded(&self) {
        if let Some(role) = self.state().stagger.take() {
            tokio::spawn(role.notify_response_started());
        }
    }

    pub(in crate::agent_profiles) fn tool_call(&self, name: &str, input: &Value) {
        self.responded();
        self.state()
            .tool_calls
            .push(crate::workflows::runtime::AgentToolCall {
                name: name.to_owned(),
                state: "running".into(),
                input_preview: clip_preview(&input.to_string()),
                result_preview: String::new(),
            });
    }

    pub(in crate::agent_profiles) fn tool_result(&self, name: &str, output: &ToolOutput) -> bool {
        let mut state = self.state();
        if let Some(call) = state
            .tool_calls
            .iter_mut()
            .rev()
            .find(|call| call.name == name && call.state == "running")
        {
            call.state = if output.is_error {
                "failed"
            } else {
                "completed"
            }
            .into();
            call.result_preview = clip_preview(&output.content);
        }
        if self.schema.is_none()
            || name != noa_code_tools::StructuredOutput::NAME
            || !output.is_error
        {
            return false;
        }
        state.failed_validations += 1;
        state.last_validation_error = Some(output.content.clone());
        state.failed_validations >= self.schema_attempts
    }

    fn validation_exhausted(&self, state: &WorkflowAgentState) -> Option<String> {
        (state.failed_validations >= self.schema_attempts).then(|| {
            format!(
                "Workflow agent failed structured output validation after {} attempts: {}",
                self.schema_attempts,
                state
                    .last_validation_error
                    .as_deref()
                    .unwrap_or("invalid output")
            )
        })
    }

    fn finish(
        &self,
        output: ToolOutput,
        interrupt: &Interrupt,
    ) -> Result<
        crate::workflows::runtime::AgentCallOutcome,
        crate::workflows::runtime::AgentCallError,
    > {
        use crate::workflows::runtime::{AgentCallError, AgentCallOutcome};

        let mut state = self.state();
        if let Some(failure) = self.validation_exhausted(&state) {
            return Err(AgentCallError::Failed(failure));
        }
        if interrupt.requested() {
            return Err(AgentCallError::Stopped);
        }
        if let Some(error) = state.error.take() {
            return Err(if error.contains("The subagent stalled") {
                AgentCallError::Stalled
            } else if error.to_ascii_lowercase().contains("idle") {
                AgentCallError::StreamIdle
            } else {
                AgentCallError::ApiError(error)
            });
        }
        if output.is_error {
            return Err(AgentCallError::Failed(output.content));
        }
        let reply = state.reply.take().unwrap_or_default();
        let value = match &self.schema {
            Some(schema) => match state.answer.take() {
                Some(answer) => answer,
                None => serde_json::from_str::<Value>(reply.trim())
                    .map_err(|_| {
                        "Subagent did not return valid JSON matching the schema.".to_owned()
                    })
                    .and_then(|parsed| {
                        noa_code_tools::StructuredOutput::new(&schema.to_string())
                            .and_then(|validator| validator.validate(parsed))
                    })
                    .map_err(|error| {
                        AgentCallError::Failed(format!(
                            "Workflow agent failed structured output validation: {error}"
                        ))
                    })?,
            },
            None => Value::String(reply),
        };
        Ok(AgentCallOutcome {
            value,
            tokens: state.tokens,
            tool_calls: std::mem::take(&mut state.tool_calls),
        })
    }
}

fn clip_preview(text: &str) -> String {
    match text.char_indices().nth(160) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

fn workflow_agent_cwd(delegator: &Delegator, requested: Option<&str>) -> Result<PathBuf, String> {
    let Some(requested) = requested.map(str::trim).filter(|dir| !dir.is_empty()) else {
        return Ok(delegator.cwd.clone());
    };
    let path = Path::new(requested);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        delegator.cwd.join(path)
    };
    let resolved = joined
        .canonicalize()
        .ok()
        .filter(|dir| dir.is_dir())
        .ok_or_else(|| format!("Workflow agent cwd {requested:?} is not a directory."))?;
    let inside = std::iter::once(delegator.cwd.clone())
        .chain(delegator.settings.permissions.additional_directories())
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| resolved.starts_with(root));
    if inside {
        Ok(resolved)
    } else {
        Err(format!(
            "Workflow agent cwd {} is outside the session's working directories.",
            resolved.display()
        ))
    }
}

impl crate::workflows::runtime::WorkflowAgentExecutor for SkillRunner {
    fn bind_context(&self) -> crate::workflows::runtime::ContextBinder {
        let hooks = sdk_hooks::active_tool_hooks();
        let usage = SESSION_USAGE.try_with(Clone::clone).ok().flatten();
        Box::new(move |drive| {
            Box::pin(SESSION_USAGE.scope(
                usage,
                sdk_hooks::with_tool_hooks(
                    hooks,
                    noa_code_tools::checkpoints::with_checkpoint(None, drive),
                ),
            ))
        })
    }

    fn run_agent(
        &self,
        spec: crate::workflows::runtime::AgentCallSpec,
        interrupt: Interrupt,
        stagger_role: crate::workflows::StaggerRole,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        crate::workflows::runtime::AgentCallOutcome,
                        crate::workflows::runtime::AgentCallError,
                    >,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            use crate::workflows::runtime::AgentCallError;

            if interrupt.requested() {
                return Err(AgentCallError::Stopped);
            }
            let delegator = &self.delegator;
            let agent_type = spec
                .agent_type
                .clone()
                .unwrap_or_else(|| "general-purpose".into());
            if let Err(denied) = delegator
                .settings
                .permissions
                .authorize_agent(&agent_type, delegator.approve)
            {
                return Err(AgentCallError::Failed(denied.content));
            }
            let profiles = delegator.refresh_profiles();
            let Some(definition) = profiles
                .get(&agent_type)
                .filter(|_| delegator.permits_agent(&agent_type))
                .cloned()
            else {
                return Err(AgentCallError::Failed(format!(
                    "Unknown agent type {agent_type:?}."
                )));
            };
            let cwd = workflow_agent_cwd(delegator, spec.cwd.as_deref())
                .map_err(AgentCallError::Failed)?;
            let link = WorkflowLink {
                state: Arc::new(Mutex::new(WorkflowAgentState {
                    stagger: Some(stagger_role),
                    ..WorkflowAgentState::default()
                })),
                tools: spec.tools.clone(),
                schema: spec.schema.clone(),
                stall: spec
                    .stall_ms
                    .filter(|ms| *ms > 0)
                    .map(Duration::from_millis),
                schema_attempts: delegator.settings.structured_output_attempts().max(1),
            };
            let task = DelegatedTask {
                agent: agent_type,
                agent_was_explicit: spec.agent_type.is_some(),
                description: spec
                    .label
                    .clone()
                    .unwrap_or_else(|| "Workflow agent".into()),
                name: None,
                prompt: spec.prompt.clone(),
                model: spec.model.clone(),
                effort: spec.effort.clone(),
                worktree: false,
                background: false,
            };
            let mut scope = self.scope.clone();
            scope.interrupt = Some(interrupt.clone());
            let output = delegator
                .run(
                    task,
                    definition,
                    cwd,
                    scope,
                    AgentRun {
                        workflow: Some(link.clone()),
                        ..AgentRun::default()
                    },
                )
                .await;
            link.finish(output, &interrupt)
        })
    }
}
