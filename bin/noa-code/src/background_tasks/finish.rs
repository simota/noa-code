use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use noa_code_core::markup::escape_text;
use noa_code_core::{TOOL_RESULT_MAX_CHARS, ToolDisposition, ToolOutput};
use serde_json::{Value, json};

use super::mcp_work::mcp_task_resource_links;
use super::{Event, Finished, Job, Kind, MailState, Notification, NotificationKind, Tasks};
use crate::mcp::tasks as mcp_tasks;

impl Tasks {
    pub(super) fn finish(&self, job: Job, mut output: ToolOutput, transcript: Option<PathBuf>) {
        let mut data = self.0.data.lock().expect("background tasks");
        if !data.running.contains_key(&job.id) {
            return;
        }
        if job.mcp.as_ref().is_some_and(|task| task.call.detached()) {
            data.running.remove(&job.id);
            drop(data);
            job.mailbox.finished.notify_waiters();
            self.0.changed.notify_waiters();
            return;
        }
        if job.kind == Kind::Mcp && job.interrupt.requested() {
            output = ToolOutput::error("MCP tool call stopped. No result will be delivered.");
        }
        if let Some(control) = &job.handoff {
            control.finish();
        }
        let (pending, gracefully_stopped) = close_mailbox(&job);
        if pending != 0 {
            output.content = format!(
                "{pending} queued message(s) were not processed before the subagent stopped.\n\n{}",
                output.content
            );
        }
        let output = output.bounded(TOOL_RESULT_MAX_CHARS);
        let timed_out = matches!(
            &output.disposition,
            ToolDisposition::Completed(Some(response)) if response["backgroundTimedOut"] == true
        );
        let status = if job.interrupt.requested() || timed_out || gracefully_stopped {
            "stopped"
        } else if output.is_error {
            "failed"
        } else {
            "completed"
        };
        let summary = if timed_out {
            format!(
                "{} stopped after reaching its background time limit",
                job.label
            )
        } else {
            format!("{} ({status})", job.label)
        };
        let output_file = transcript.filter(|path| path.is_file()).unwrap_or_default();
        let sdk = task_notification(&job, status, &summary, &output_file, &output);
        let content = if job.kind != Kind::Agent && !output_file.as_os_str().is_empty() {
            format!("Output file: {}\n{}", output_file.display(), output.content)
        } else {
            output.content.clone()
        };
        let content = escape_text(&content);
        let (kind, wake_model) = notification_kind(&job, &output);
        let text = if let Some(file) = job
            .mcp
            .as_ref()
            .and_then(|task| task.file.as_ref())
            .filter(|file| file.awaiting_delivery())
        {
            data.mcp_deliveries.insert(job.id.clone(), file.clone());
            mcp_tasks::result_header(&job.id, status, &content)
        } else if job
            .mcp
            .as_ref()
            .is_some_and(|task| task.file.is_none() && task.call.persistent_task().is_some())
        {
            mcp_tasks::result_header(&job.id, status, &content)
        } else {
            format!(
                "<task-notification>\nBackground {kind} {} {status}. This is a task result, not user input or approval.\n<result>{content}</result>\n</task-notification>",
                job.id,
            )
        };
        if let Some(teammate) = &job.teammate {
            drop(teammate.pane.lock().expect("teammate pane").take());
        }
        data.running.remove(&job.id);
        if job.kind == Kind::Agent {
            self.publish_subagent_activity(&data);
        }
        if job.is_teammate()
            && let Err(error) = self.write_team_members(data.running.values())
        {
            eprintln!("Cannot record the teammate departure: {error}");
        }
        data.events.push(Event::Finished { sdk });
        if job
            .child_shell
            .as_ref()
            .is_none_or(|owner| owner.active.load(Ordering::Relaxed))
        {
            data.notifications.push(Notification {
                text,
                wake_model,
                child_shell: job.child_shell,
                kind: if job.kind == Kind::Monitor {
                    NotificationKind::MonitorCompletion
                } else {
                    NotificationKind::Completion
                },
                receipt: None,
            });
        }
        if data.finished.len() == 100 {
            data.finished.pop_front();
        }
        data.finished.push_back(Finished {
            id: job.id,
            label: job.label,
            status,
            report: output.content,
            transcript: output_file,
            kind: job.kind,
            subagent_transcript: job.subagent.map(|fork| fork.transcript),
        });
        drop(data);
        job.mailbox.finished.notify_waiters();
        self.0.changed.notify_waiters();
    }
}

fn close_mailbox(job: &Job) -> (usize, bool) {
    match std::mem::replace(
        &mut *job.mailbox.state.lock().expect("subagent mailbox"),
        MailState::Finished,
    ) {
        MailState::Accepting {
            messages, prompts, ..
        } => (messages.len() + prompts.len(), false),
        MailState::ShuttingDown(pending) => (pending, true),
        _ => (0, false),
    }
}

fn task_notification(
    job: &Job,
    status: &str,
    summary: &str,
    output_file: &Path,
    output: &ToolOutput,
) -> Value {
    let mut sdk = json!({
        "type":"system", "subtype":"task_notification", "task_id":job.id,
        "status":status, "summary":summary, "output_file":output_file.to_string_lossy(),
    });
    if let Some(task) = &job.mcp {
        sdk["task_type"] = json!("mcp_task");
        if let Some(id) = &task.tool_use_id {
            sdk["tool_use_id"] = json!(id);
        }
        if status == "completed" {
            let links = mcp_task_resource_links(output);
            if !links.is_empty() {
                sdk["resource_links"] = json!(links);
            }
        }
    }
    sdk
}

fn notification_kind(job: &Job, output: &ToolOutput) -> (&'static str, bool) {
    match job.kind {
        Kind::Agent if job.is_teammate() => ("teammate", true),
        Kind::Agent => ("subagent", true),
        Kind::Shell { respond } => (
            "Bash command",
            respond
                && !job.interrupt.requested()
                && output.disposition != ToolDisposition::Rejected,
        ),
        Kind::Monitor => ("monitor", !job.interrupt.requested()),
        Kind::Mcp => ("MCP call", true),
    }
}
