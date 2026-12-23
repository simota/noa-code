use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use noa_code_agent::Interrupt;
use serde_json::Value;

use super::run_state::{LiveAgentControls, WorkflowRun};
use super::{
    AgentCallError, AgentCallSpec, AgentRecord, AgentStatus, MAX_AGENT_ATTEMPTS,
    MAX_AGENTS_PER_RUN, WorkflowAgentExecutor, parse_agent_spec,
};
use crate::js_sandbox::HostBridge;
use crate::workflows::schema::check_schema_contradictions;
use crate::workflows::{PrefixKey, WorkflowRunner};

pub(super) struct WorkflowBridge {
    pub(super) run: Arc<WorkflowRun>,
    pub(super) runner: Arc<WorkflowRunner>,
    pub(super) executor: Arc<dyn WorkflowAgentExecutor>,
    pub(super) cwd: PathBuf,
    pub(super) default_model: String,
    pub(super) default_effort: String,
}

impl HostBridge for WorkflowBridge {
    fn notify(&self, op: &str, payload: Value) {
        let mut state = self.run.state.lock().expect("workflow run state");
        match op {
            "phase" => {
                if let Some(title) = payload.get("title").and_then(Value::as_str)
                    && !title.is_empty()
                {
                    state.ensure_phase(title);
                }
            }
            "log" => {
                if let Some(message) = payload.get("message").and_then(Value::as_str) {
                    state.logs.push(message.to_owned());
                }
            }
            _ => {}
        }
    }

    fn call(
        &self,
        op: String,
        payload: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>> {
        Box::pin(async move {
            if op != "agent" {
                return Err(format!("Unsupported workflow host operation `{op}`."));
            }
            self.execute_agent_call(payload).await
        })
    }
}

impl WorkflowBridge {
    async fn execute_agent_call(&self, payload: Value) -> Result<Value, String> {
        let spec = parse_agent_spec(&payload)?;
        if let Some(schema) = &spec.schema {
            check_schema_contradictions(schema)?;
        }

        let fingerprint = spec.fingerprint();
        let (index, agent_id) = self.register_agent(&spec, &fingerprint)?;

        if let Some(cached) = self.replayed(index, &fingerprint) {
            return Ok(cached);
        }

        self.run.pause.wait_if_paused(&self.run.interrupt).await;
        if self.run.interrupt.requested() {
            self.update_agent(index, |record| record.status = AgentStatus::Stopped);
            return Ok(Value::Null);
        }

        let prefix = self.prefix_key(&spec);

        let mut attempt_reasons: Vec<&'static str> = Vec::new();
        for attempt in 1..=MAX_AGENT_ATTEMPTS {
            self.run.pause.wait_if_paused(&self.run.interrupt).await;
            if self.run.interrupt.requested() {
                self.update_agent(index, |record| record.status = AgentStatus::Stopped);
                return Ok(Value::Null);
            }

            let controls = self.begin_attempt(&agent_id, index, attempt, &attempt_reasons);
            let forwarder =
                forward_run_interrupt(self.run.interrupt.clone(), controls.interrupt.clone());

            let result = self
                .runner
                .run_agent(prefix.clone(), |stagger_role| {
                    let executor = self.executor.clone();
                    let spec = spec.clone();
                    let interrupt = controls.interrupt.clone();
                    async move { executor.run_agent(spec, interrupt, stagger_role).await }
                })
                .await;
            forwarder.abort();

            {
                let mut state = self.run.state.lock().expect("workflow run state");
                state.agent_controls.remove(&agent_id);
            }

            match result {
                Ok(outcome) => {
                    let mut state = self.run.state.lock().expect("workflow run state");
                    state.total_tokens = state.total_tokens.saturating_add(outcome.tokens);
                    if let Some(record) = state.agents.get_mut(index) {
                        record.status = AgentStatus::Completed;
                        record.tokens = record.tokens.saturating_add(outcome.tokens);
                        record.tool_calls = outcome.tool_calls;
                        record.result = Some(outcome.value.clone());
                        record.error = None;
                    }
                    state.update_large_warning();
                    return Ok(outcome.value);
                }
                Err(error) => {
                    if let Some(settled) =
                        self.settle_failure(index, &controls, error, &mut attempt_reasons)
                    {
                        return settled;
                    }
                }
            }
        }

        let exhaustion = exhaustion_message(&attempt_reasons);
        self.update_agent(index, |record| {
            record.status = AgentStatus::Failed;
            record.error = Some(exhaustion.clone());
        });
        Err(exhaustion)
    }

    fn register_agent(
        &self,
        spec: &AgentCallSpec,
        fingerprint: &str,
    ) -> Result<(usize, String), String> {
        let mut state = self.run.state.lock().expect("workflow run state");
        let index = state.agents.len();
        if index >= MAX_AGENTS_PER_RUN {
            return Err(format!(
                "Workflow exceeded the limit of {MAX_AGENTS_PER_RUN} agent() calls per run."
            ));
        }
        let agent_id = format!("a{}", index + 1);
        let phase = state.current_phase.clone();
        state.ensure_phase(&phase);
        state.agents.push(AgentRecord {
            id: agent_id.clone(),
            phase,
            label: spec
                .label
                .clone()
                .unwrap_or_else(|| format!("agent-{}", index + 1)),
            prompt: spec.prompt.clone(),
            fingerprint: fingerprint.to_owned(),
            status: AgentStatus::Queued,
            attempt: 1,
            last_attempt_reason: None,
            tokens: 0,
            tool_calls: Vec::new(),
            result: None,
            error: None,
        });
        state.update_large_warning();
        Ok((index, agent_id))
    }

    fn replayed(&self, index: usize, fingerprint: &str) -> Option<Value> {
        let cached = {
            let mut replay = self.run.replay.lock().expect("workflow replay cache");
            replay
                .as_mut()
                .and_then(|cache| cache.lookup(index, fingerprint))
        }?;
        self.update_agent(index, |record| {
            record.status = AgentStatus::Completed;
            record.result = Some(cached.clone());
        });
        Some(cached)
    }

    fn update_agent(&self, index: usize, update: impl FnOnce(&mut AgentRecord)) {
        let mut state = self.run.state.lock().expect("workflow run state");
        if let Some(record) = state.agents.get_mut(index) {
            update(record);
        }
    }

    fn prefix_key(&self, spec: &AgentCallSpec) -> PrefixKey {
        PrefixKey {
            model: spec
                .model
                .clone()
                .unwrap_or_else(|| self.default_model.clone()),
            effort: spec
                .effort
                .clone()
                .unwrap_or_else(|| self.default_effort.clone()),
            agent_type: spec
                .agent_type
                .clone()
                .unwrap_or_else(|| "general-purpose".into()),
            tools: spec
                .tools
                .as_ref()
                .map(|tools| tools.join(","))
                .unwrap_or_default(),
            cwd: spec
                .cwd
                .clone()
                .unwrap_or_else(|| self.cwd.to_string_lossy().into_owned()),
        }
    }

    fn begin_attempt(
        &self,
        agent_id: &str,
        index: usize,
        attempt: usize,
        attempt_reasons: &[&'static str],
    ) -> LiveAgentControls {
        let controls = LiveAgentControls {
            interrupt: Interrupt::default(),
            restart_requested: Arc::new(AtomicBool::new(false)),
            stopped_by_user: Arc::new(AtomicBool::new(false)),
        };
        let mut state = self.run.state.lock().expect("workflow run state");
        state
            .agent_controls
            .insert(agent_id.to_owned(), controls.clone());
        if let Some(record) = state.agents.get_mut(index) {
            record.status = AgentStatus::Running;
            record.attempt = attempt;
            if attempt > 1 {
                record.last_attempt_reason = Some(
                    attempt_reasons
                        .last()
                        .copied()
                        .unwrap_or("restarted")
                        .to_owned(),
                );
            }
        }
        controls
    }

    fn settle_failure(
        &self,
        index: usize,
        controls: &LiveAgentControls,
        error: AgentCallError,
        attempt_reasons: &mut Vec<&'static str>,
    ) -> Option<Result<Value, String>> {
        if controls.stopped_by_user.load(Ordering::SeqCst) {
            self.update_agent(index, |record| {
                record.status = AgentStatus::Failed;
                record.error = Some("Stopped by user".into());
            });
            return Some(Ok(Value::Null));
        }
        if self.run.interrupt.requested() {
            self.update_agent(index, |record| record.status = AgentStatus::Stopped);
            return Some(Ok(Value::Null));
        }
        if controls.restart_requested.load(Ordering::SeqCst) {
            attempt_reasons.push("restarted");
            return None;
        }
        match error {
            AgentCallError::Stalled => {
                attempt_reasons.push("stalled");
                None
            }
            AgentCallError::StreamIdle => {
                attempt_reasons.push("lost reply");
                None
            }
            AgentCallError::Stopped => {
                self.update_agent(index, |record| record.status = AgentStatus::Stopped);
                Some(Ok(Value::Null))
            }
            AgentCallError::ApiError(message) => {
                self.update_agent(index, |record| {
                    record.status = AgentStatus::Failed;
                    record.error = Some(message);
                });
                Some(Ok(Value::Null))
            }
            AgentCallError::Failed(message) => {
                self.update_agent(index, |record| {
                    record.status = AgentStatus::Failed;
                    record.error = Some(message.clone());
                });
                Some(Err(message))
            }
        }
    }
}

fn forward_run_interrupt(
    run_interrupt: Interrupt,
    agent_interrupt: Interrupt,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while !run_interrupt.requested() && !agent_interrupt.requested() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if run_interrupt.requested() {
            agent_interrupt.request();
        }
    })
}

fn exhaustion_message(attempt_reasons: &[&str]) -> String {
    if attempt_reasons.iter().all(|reason| *reason == "stalled") {
        format!("agent stalled on all {MAX_AGENT_ATTEMPTS} attempts")
    } else if attempt_reasons.iter().all(|reason| *reason == "lost reply") {
        format!("agent lost its reply on all {MAX_AGENT_ATTEMPTS} attempts")
    } else {
        format!(
            "agent abandoned after {MAX_AGENT_ATTEMPTS} attempts: {}",
            attempt_reasons.join(", ")
        )
    }
}
