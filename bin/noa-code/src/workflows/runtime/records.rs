use serde_json::Value;

use super::AgentToolCall;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunStatus {
    Running,
    Paused,
    Completed,
    Failed,
    Stopped,
}

impl RunStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }

    pub(crate) fn is_live(self) -> bool {
        matches!(self, Self::Running | Self::Paused)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Stopped,
}

impl AgentStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AgentRecord {
    pub id: String,
    pub phase: String,
    pub label: String,
    pub prompt: String,
    pub fingerprint: String,
    pub status: AgentStatus,
    pub attempt: usize,
    pub last_attempt_reason: Option<String>,
    pub tokens: u64,
    pub tool_calls: Vec<AgentToolCall>,
    pub result: Option<Value>,
    pub error: Option<String>,
}

impl AgentRecord {
    pub(crate) fn display_name(&self) -> String {
        if self.attempt > 1 {
            format!("{} (retry {})", self.label, self.attempt - 1)
        } else {
            self.label.clone()
        }
    }
}

#[derive(Default)]
pub(super) struct StatusCounts {
    pub(super) queued: usize,
    pub(super) running: usize,
    pub(super) completed: usize,
    pub(super) failed: usize,
    pub(super) stopped: usize,
}

pub(super) fn count_agent_statuses(agents: &[AgentRecord]) -> StatusCounts {
    let mut counts = StatusCounts::default();
    for agent in agents {
        match agent.status {
            AgentStatus::Queued => counts.queued += 1,
            AgentStatus::Running => counts.running += 1,
            AgentStatus::Completed => counts.completed += 1,
            AgentStatus::Failed => counts.failed += 1,
            AgentStatus::Stopped => counts.stopped += 1,
        }
    }
    counts
}
