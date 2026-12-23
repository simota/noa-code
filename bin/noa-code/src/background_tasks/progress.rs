use serde_json::{Value, json};

use super::{Data, Event, Job, Tasks};

impl Tasks {
    pub(super) fn publish_subagent_activity(&self, data: &Data) {
        if let Some(run) = self.run_directory()
            && let Err(error) =
                crate::background_sessions::record_subagent_activity(run, data.has_running_agents())
        {
            eprintln!("Cannot record background subagent activity: {error}");
        }
    }

    pub(crate) fn set_progress_summary_policy(&self, policy: AgentProgressSummaryPolicy) {
        self.0
            .data
            .lock()
            .expect("background tasks")
            .progress_summary_policy = policy;
    }

    pub(crate) fn progress_summary_policy(&self) -> AgentProgressSummaryPolicy {
        self.0
            .data
            .lock()
            .expect("background tasks")
            .progress_summary_policy
    }

    pub(crate) fn emit_subagent_progress(
        &self,
        job: &Job,
        last_tool_name: &str,
        summary: Option<&str>,
    ) {
        let policy = self.progress_summary_policy();
        let event = subagent_task_progress_event(
            SubagentProgress {
                task_id: &job.id,
                tool_use_id: None,
                description: &job.label,
                subagent_type: Some(&job.agent_type),
                usage: (0, 1, 0),
                last_tool_name: Some(last_tool_name),
                summary,
            },
            policy,
        );
        let mut data = self.0.data.lock().expect("background tasks");
        data.events.push(Event::Started(event));
        self.0.changed.notify_waiters();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkerCheckinSchedule {
    waits_seconds: Vec<u64>,
    step: usize,
}

impl WorkerCheckinSchedule {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let mut waits = Vec::new();
        for part in raw.split(',') {
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let seconds = part.parse::<u64>().ok()?;
            if !(1..=86_400).contains(&seconds) {
                return None;
            }
            waits.push(seconds);
        }
        (!waits.is_empty()).then_some(Self {
            waits_seconds: waits,
            step: 0,
        })
    }

    pub(crate) fn next_wait(&mut self) -> std::time::Duration {
        let index = self.step.min(self.waits_seconds.len() - 1);
        let wait = std::time::Duration::from_secs(self.waits_seconds[index]);
        self.step = self.step.saturating_add(1);
        wait
    }

    pub(crate) fn reset(&mut self) {
        self.step = 0;
    }

    pub(crate) fn reminder_for(&self, tasks: &Tasks) -> Option<String> {
        let running = tasks.running_subagent_descriptions();
        if running.is_empty() {
            return None;
        }
        let mut message = String::from(
            "<system-reminder>Background subagents are still running. Check on their progress:\n",
        );
        for (id, label) in running {
            message.push_str(&format!("- {id}: {label}\n"));
        }
        message.push_str("</system-reminder>");
        Some(message)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AgentProgressSummaryPolicy {
    pub sdk_enabled: bool,
    pub disabled_by_env: bool,
}

impl AgentProgressSummaryPolicy {
    #[cfg(test)]
    pub(crate) const QUERY_SOURCE: &'static str = "agent_summary";

    pub(crate) fn should_request_summary(self) -> bool {
        self.sdk_enabled && !self.disabled_by_env
    }
}

pub(crate) struct SubagentProgress<'a> {
    pub(crate) task_id: &'a str,
    pub(crate) tool_use_id: Option<&'a str>,
    pub(crate) description: &'a str,
    pub(crate) subagent_type: Option<&'a str>,
    pub(crate) usage: (u64, u64, u64),
    pub(crate) last_tool_name: Option<&'a str>,
    pub(crate) summary: Option<&'a str>,
}

pub(crate) fn subagent_task_progress_event(
    progress: SubagentProgress<'_>,
    policy: AgentProgressSummaryPolicy,
) -> Value {
    let (total_tokens, tool_uses, duration_ms) = progress.usage;
    let mut event = json!({
        "type": "system",
        "subtype": "task_progress",
        "task_id": progress.task_id,
        "description": progress.description,
        "usage": {
            "total_tokens": total_tokens,
            "tool_uses": tool_uses,
            "duration_ms": duration_ms,
        },
    });
    if let Some(id) = progress.tool_use_id {
        event["tool_use_id"] = json!(id);
    }
    if let Some(kind) = progress.subagent_type {
        event["subagent_type"] = json!(kind);
    }
    if let Some(tool) = progress.last_tool_name {
        event["last_tool_name"] = json!(tool);
    }
    if policy.should_request_summary()
        && let Some(text) = progress.summary.filter(|text| !text.trim().is_empty())
    {
        event["summary"] = json!(text);
    }
    event
}
