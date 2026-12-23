use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noa_code_agent::Interrupt;
use serde_json::Value;
use tokio::sync::Notify;

use super::{AgentRecord, AgentStatus, LARGE_WORKFLOW_TOKEN_THRESHOLD, RunStatus};

#[derive(Default)]
pub(super) struct PauseGate {
    paused: AtomicBool,
    notify: Notify,
}

impl PauseGate {
    pub(super) fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
        if !paused {
            self.notify.notify_waiters();
        }
    }

    pub(super) fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub(super) async fn wait_if_paused(&self, interrupt: &Interrupt) {
        while self.paused.load(Ordering::SeqCst) {
            if interrupt.requested() {
                return;
            }
            let notified = self.notify.notified();
            if !self.paused.load(Ordering::SeqCst) {
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(50), notified).await;
        }
    }
}

#[derive(Clone)]
pub(super) struct LiveAgentControls {
    pub(super) interrupt: Interrupt,
    pub(super) restart_requested: Arc<AtomicBool>,
    pub(super) stopped_by_user: Arc<AtomicBool>,
}

pub(super) struct RunState {
    pub(super) run_id: String,
    pub(super) task_id: String,
    pub(super) name: String,
    pub(super) description: String,
    pub(super) script: String,
    pub(super) script_path: Option<PathBuf>,
    pub(super) status: RunStatus,
    pub(super) current_phase: String,
    pub(super) phases: Vec<String>,
    pub(super) logs: Vec<String>,
    pub(super) agents: Vec<AgentRecord>,
    pub(super) agent_controls: BTreeMap<String, LiveAgentControls>,
    pub(super) total_tokens: u64,
    pub(super) large_workflow_warning: bool,
    pub(super) large_threshold_agents: Option<usize>,
    pub(super) ultracode: bool,
    pub(super) result: Option<Value>,
    pub(super) error: Option<String>,
}

impl RunState {
    pub(super) fn ensure_phase(&mut self, title: &str) {
        if !self.phases.iter().any(|existing| existing == title) {
            self.phases.push(title.to_owned());
        }
        self.current_phase = title.to_owned();
    }

    pub(super) fn update_large_warning(&mut self) {
        if self.ultracode {
            self.large_workflow_warning = false;
            return;
        }
        let over_agents = self
            .large_threshold_agents
            .is_some_and(|limit| self.agents.len() > limit);
        let over_tokens = self.total_tokens > LARGE_WORKFLOW_TOKEN_THRESHOLD;
        self.large_workflow_warning = over_agents || over_tokens;
    }

    pub(super) fn has_active_agents(&self) -> bool {
        self.agents
            .iter()
            .any(|agent| matches!(agent.status, AgentStatus::Running | AgentStatus::Queued))
    }
}

pub(super) struct ReplayCache {
    prior: Vec<AgentRecord>,
    invalidated: bool,
}

impl ReplayCache {
    pub(super) fn from_records(prior: Vec<AgentRecord>) -> Self {
        Self {
            prior,
            invalidated: false,
        }
    }

    pub(super) fn lookup(&mut self, index: usize, fingerprint: &str) -> Option<Value> {
        if self.invalidated {
            return None;
        }
        let Some(entry) = self.prior.get(index) else {
            self.invalidated = true;
            return None;
        };
        if entry.status != AgentStatus::Completed || entry.fingerprint != fingerprint {
            self.invalidated = true;
            return None;
        }
        entry.result.clone()
    }
}

pub(super) struct WorkflowRun {
    pub(super) state: Mutex<RunState>,
    pub(super) interrupt: Interrupt,
    pub(super) pause: Arc<PauseGate>,
    pub(super) replay: Mutex<Option<ReplayCache>>,
}

#[derive(Clone, Debug)]
pub(crate) struct RunSnapshot {
    pub run_id: String,
    pub task_id: String,
    pub name: String,
    pub description: String,
    pub script: String,
    pub script_path: Option<PathBuf>,
    pub status: RunStatus,
    pub phases: Vec<String>,
    pub logs: Vec<String>,
    pub agents: Vec<AgentRecord>,
    pub total_tokens: u64,
    pub large_workflow_warning: bool,
    pub result: Option<Value>,
    pub error: Option<String>,
}

impl WorkflowRun {
    pub(super) fn snapshot(&self) -> RunSnapshot {
        let state = self.state.lock().expect("workflow run state");
        RunSnapshot {
            run_id: state.run_id.clone(),
            task_id: state.task_id.clone(),
            name: state.name.clone(),
            description: state.description.clone(),
            script: state.script.clone(),
            script_path: state.script_path.clone(),
            status: state.status,
            phases: state.phases.clone(),
            logs: state.logs.clone(),
            agents: state.agents.clone(),
            total_tokens: state.total_tokens,
            large_workflow_warning: state.large_workflow_warning,
            result: state.result.clone(),
            error: state.error.clone(),
        }
    }
}

pub(super) fn format_workflow_completion(state: &RunState, result: &Value) -> String {
    let body = match result {
        Value::String(text) => text.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    };
    format!(
        "Workflow {} ({}) completed ({} agents, {} tokens).\n\n{body}",
        state.run_id,
        state.name,
        state.agents.len(),
        state.total_tokens
    )
}
