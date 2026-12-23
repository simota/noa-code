use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::Arc;

use noa_code_agent::StopTask;
use noa_code_core::{Tool, ToolOutput};
use noa_code_tools::{Approval, PermissionRules};

use super::{CHILD_SHELL, Job, Kind, Tasks};
use crate::managed_sessions;

#[derive(Clone, Copy)]
pub enum Command<'a> {
    List,
    Bashes,
    Show(&'a str),
    Stop(&'a str),
    Answer(&'a str),
    Usage,
}

impl<'a> Command<'a> {
    pub fn parse(prompt: &'a str) -> Option<Self> {
        let prompt = prompt.trim();
        let (command, arguments) = prompt
            .split_once(char::is_whitespace)
            .unwrap_or((prompt, ""));
        if !matches!(command, "/tasks" | "/bashes") {
            return None;
        }
        let arguments = arguments.trim();
        let (action, target) = arguments
            .split_once(char::is_whitespace)
            .unwrap_or((arguments, ""));
        Some(match (action, target.trim()) {
            ("", _) if command == "/bashes" => Self::Bashes,
            ("", _) => Self::List,
            ("stop", "") | ("show", "") => Self::Usage,
            ("answer", "") if command == "/tasks" => Self::Usage,
            ("stop", target) => Self::Stop(target),
            ("answer", target) if command == "/tasks" => Self::Answer(target),
            ("show", target) => Self::Show(target),
            (_, _) => Self::Show(arguments),
        })
    }
}

impl Tasks {
    pub(crate) fn stop_or_dismiss_subagent(&self, id: &str) -> String {
        match self.stop(id) {
            Ok(id) => format!("Stop requested for background task {id}."),
            Err(error) => {
                let mut data = self.0.data.lock().expect("background tasks");
                let previous = data.finished.len();
                data.finished
                    .retain(|task| task.id != id || task.subagent_transcript.is_none());
                if data.finished.len() == previous {
                    error
                } else {
                    format!("Dismissed subagent {id} from the task list.")
                }
            }
        }
    }

    pub fn command(&self, command: Command<'_>) -> String {
        match command {
            Command::Stop(target) => match self.stop(target) {
                Ok(id) => format!("Stop requested for background task {id}."),
                Err(error) => error,
            },
            Command::Usage => {
                "Use /tasks, /tasks <ID or name>, /tasks stop <ID or name>, or /tasks answer <ID or name>.".into()
            }
            Command::Answer(target) => self.reopen_mcp_question(target)
                .map_or_else(str::to_owned, |()| String::new()),
            Command::List | Command::Bashes => self.describe(None),
            Command::Show(target) => self.describe(Some(target)),
        }
    }

    fn describe(&self, target: Option<&str>) -> String {
        let data = self.0.data.lock().expect("background tasks");
        let id = target.and_then(|target| managed_sessions::parse_session_id(target).ok());
        let matches = |job_id: &str, label: &str| {
            target.is_none_or(|name| id.as_deref().map_or(label == name, |id| job_id == id))
        };
        let mut report = String::new();
        let mut matched = 0;
        for job in data
            .running
            .values()
            .filter(|job| matches(&job.id, &job.label))
        {
            let status = if job.interrupt.requested() || job.is_shutting_down() {
                "stopping"
            } else if job
                .mcp
                .as_ref()
                .is_some_and(|task| task.question.is_deferred())
            {
                "awaiting input"
            } else if data
                .approvals
                .iter()
                .any(|request| request.job.id == job.id)
            {
                "awaiting approval"
            } else if job.is_idle() {
                "idle"
            } else {
                "running"
            };
            writeln!(report, "{status}  {}  {}", job.id, job.label).expect("string formatting");
            if target.is_some()
                && let Some(path) = &job.output_path
            {
                writeln!(report, "Output: {}", path.display()).expect("string formatting");
            }
            if target.is_some()
                && let Some(progress) = job.mcp.as_ref().and_then(|task| task.call.progress())
            {
                writeln!(report, "Progress: {progress}").expect("string formatting");
            }
            if target.is_some() && status == "awaiting input" {
                writeln!(report, "Answer with /tasks answer {}", job.id)
                    .expect("string formatting");
            }
            matched += 1;
        }
        for job in data
            .finished
            .iter()
            .rev()
            .filter(|job| matches(&job.id, &job.label))
        {
            writeln!(report, "{}  {}  {}", job.status, job.id, job.label)
                .expect("string formatting");
            if target.is_some() {
                if !job.transcript.as_os_str().is_empty() {
                    let label = if job.kind == Kind::Agent {
                        "Transcript"
                    } else {
                        "Output"
                    };
                    writeln!(report, "{label}: {}", job.transcript.display())
                        .expect("string formatting");
                }
                writeln!(report, "{}", job.report).expect("string formatting");
            }
            matched += 1;
        }
        match (target, matched) {
            (None, 0) => "No background tasks in this conversation.".into(),
            (Some(_), 0) => "No background task has that ID or name.".into(),
            (Some(_), 2..) => {
                "Several background tasks have that name. Use a task ID from /tasks.".into()
            }
            _ => report.trim_end().to_owned(),
        }
    }

    pub fn matching(&self, target: &str, ancestors: &[String]) -> Vec<Job> {
        let data = self.0.data.lock().expect("background tasks");
        let id = managed_sessions::parse_session_id(target).ok();
        data.running
            .values()
            .filter(|job| {
                job.kind == Kind::Agent
                    && job.ancestors.starts_with(ancestors)
                    && id
                        .as_deref()
                        .map_or(job.name.as_deref() == Some(target), |id| job.id == id)
            })
            .take(2)
            .cloned()
            .collect()
    }

    pub(crate) fn teammates(&self) -> Vec<Job> {
        let data = self.0.data.lock().expect("background tasks");
        data.teammates
            .values()
            .filter_map(|id| data.running.get(id))
            .cloned()
            .collect()
    }

    pub(crate) fn addressed_teammate(&self, name: &str) -> Result<Option<Job>, &'static str> {
        let data = self.0.data.lock().expect("background tasks");
        let Some(id) = data.teammates.get(name) else {
            return Ok(None);
        };
        data.running
            .get(id)
            .cloned()
            .map(Some)
            .ok_or("The teammate has stopped.")
    }

    pub(crate) fn stopped_teammate_id(&self, target: &str) -> Option<String> {
        let data = self.0.data.lock().expect("background tasks");
        let id = managed_sessions::parse_session_id(target)
            .ok()
            .filter(|id| data.teammates.values().any(|known| known == id));
        let id = id.as_ref().or_else(|| data.teammates.get(target))?;
        (!data.running.contains_key(id)).then(|| id.clone())
    }

    pub(crate) fn has_teammates(&self) -> bool {
        self.0
            .data
            .lock()
            .expect("background tasks")
            .running
            .values()
            .any(Job::is_teammate)
    }

    pub fn stop(&self, target: &str) -> Result<String, String> {
        self.stop_for(target, &[], true)
    }

    pub(crate) fn confirm_stop_agents(&self, now: std::time::Instant) -> String {
        let mut data = self.0.data.lock().expect("background tasks");
        let pending = data.confirm_agent_stop.take();
        if !data.running.values().any(Job::is_stoppable_subagent) {
            return "No running background subagents.".into();
        }
        if pending.is_none_or(|until| now >= until) {
            data.confirm_agent_stop = Some(now + std::time::Duration::from_secs(3));
            return "Repeat the shortcut within 3s to stop background subagents.".into();
        }
        let stopped: BTreeSet<_> = data
            .running
            .values()
            .filter(|job| job.is_stoppable_subagent())
            .filter(|job| job.request_stop(true))
            .map(|job| job.id.as_str())
            .collect();
        for job in data
            .running
            .values()
            .filter(|job| !job.interrupt.requested())
        {
            if job.ancestors.iter().any(|id| stopped.contains(id.as_str())) {
                job.request_stop(true);
            }
        }
        let count = stopped.len();
        data.approvals
            .retain(|request| !request.job.interrupt.requested());
        match count {
            0 => "No running background subagents.".into(),
            1 => "Stop requested for 1 background subagent.".into(),
            _ => format!("Stop requested for {count} background subagents."),
        }
    }

    pub fn stop_tool(&self, rules: Arc<PermissionRules>, approve: Approval) -> Box<dyn Tool> {
        let tasks = self.clone();
        let permissions = rules.clone();
        let tool = Box::new(StopTask(move |id: &str| {
            if let Err(error) = permissions.authorize_task_stop(id, approve) {
                return error;
            }
            let owner = CHILD_SHELL.try_with(Clone::clone).ok();
            let ancestors = owner.as_ref().map_or(&[][..], |child| &child.ancestors);
            match tasks.stop_for(id, ancestors, false) {
                Ok(id) => ToolOutput::ok(format!("Stop requested for background task {id}.")),
                Err(error) => ToolOutput::error(error),
            }
        }));
        crate::tool_selection::with_live_permissions(tool, &rules)
    }

    fn stop_for(
        &self,
        target: &str,
        ancestors: &[String],
        from_user: bool,
    ) -> Result<String, String> {
        let mut data = self.0.data.lock().expect("background tasks");
        let id = managed_sessions::parse_session_id(target).ok();
        let visible = || {
            data.running
                .values()
                .filter(|job| job.ancestors.starts_with(ancestors))
        };
        let mut matches =
            visible().filter(|job| id.as_deref().map_or(job.label == target, |id| job.id == id));
        let Some(job) = matches.next() else {
            let available = visible()
                .map(|job| format!("{} {}", job.id, job.label))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(if available.is_empty() {
                "No running background task has that ID or name.".into()
            } else {
                format!(
                    "No running background task has that ID or name. Running tasks: {available}"
                )
            });
        };
        if matches.next().is_some() {
            return Err("Several background tasks have that name. Use a task ID.".into());
        }
        if !job.request_stop(from_user) {
            return Err("This subagent has already finished.".into());
        }
        let id = job.id.clone();
        for job in data.running.values() {
            if job.ancestors.contains(&id) {
                job.request_stop(from_user);
            }
        }
        data.approvals
            .retain(|request| !request.job.interrupt.requested());
        Ok(id)
    }
}
