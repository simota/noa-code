use std::collections::BTreeSet;
use std::future::Future;
use std::io;
use std::sync::Arc;

use noa_code_agent::{Interrupt, MessageLog};
use noa_code_core::{Block, Message, ToolDisposition, ToolOutput};
use noa_code_tools::mcp::{BackgroundCalls, BackgroundWork, RunningTool, TaskMode};
use serde_json::{Value, json};

use super::shells::ProcessOutput;
use super::{Event, Kind, McpCleanup, Notification, NotificationKind, Tasks, current_subagent_id};
use crate::mcp::elicitation::TaskQuestion;
use crate::mcp::tasks as mcp_tasks;
use crate::mcp::tasks::{Store as McpTaskStore, TaskFile as McpTaskFile};
use crate::{managed_sessions, tui};

#[derive(Clone)]
pub(super) struct McpTask {
    pub(super) call: RunningTool,
    pub(super) question: Arc<TaskQuestion>,
    pub(super) tool_use_id: Option<String>,
    pub(super) file: Option<McpTaskFile>,
}

impl McpTask {
    fn save(&self, name: &str) {
        if let Some(file) = &self.file
            && let Some(task) = self.call.persistent_task()
            && let Err(error) = file.save(&task, name, self.tool_use_id.as_deref())
        {
            eprintln!("Cannot save the MCP task for resume: {error}");
        }
    }

    pub(super) fn forget(&self) {
        if let Some(file) = &self.file
            && let Err(error) = file.remove()
        {
            eprintln!("Cannot retire saved MCP task: {error}");
        }
    }
}

fn mcp_delivery_ids(message: &Message) -> impl Iterator<Item = &str> {
    message.blocks.iter().filter_map(|block| match block {
        Block::Text(text) => mcp_tasks::delivered_id(text),
        _ => None,
    })
}

pub(super) fn mcp_task_resource_links(output: &ToolOutput) -> Vec<Value> {
    let ToolDisposition::Completed(Some(Value::Array(items))) = &output.disposition else {
        return Vec::new();
    };
    let mut links = Vec::new();
    let mut bytes = 2;
    for item in items.iter().filter(|item| item["type"] == "resource_link") {
        let (Some(uri), Some(name)) = (item["uri"].as_str(), item["name"].as_str()) else {
            continue;
        };
        if !noa_code_tools::mcp::valid_resource_uri(uri) {
            continue;
        }
        let mut link = json!({"uri":uri,"name":name});
        for key in ["title", "description", "mimeType"] {
            if let Some(value) = item[key].as_str() {
                link[key] = json!(value);
            }
        }
        bytes += link.to_string().len() + usize::from(!links.is_empty());
        if bytes > 64 * 1024 {
            break;
        }
        links.push(link);
        if links.len() == 50 {
            break;
        }
    }
    links
}

pub(crate) struct McpTaskView {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) call: RunningTool,
    pub(crate) question: Arc<TaskQuestion>,
    pub(crate) stopping: bool,
}

impl McpTaskView {
    pub(crate) fn status(&self) -> &'static str {
        if self.stopping {
            "stopping"
        } else if self.question.is_deferred() {
            "awaiting input"
        } else {
            "running"
        }
    }
}

impl Tasks {
    pub(crate) fn mcp_background_calls(
        &self,
        delay: Option<std::time::Duration>,
        mode: TaskMode,
        storage: Option<McpTaskStore>,
    ) -> BackgroundCalls {
        let tasks = self.clone();
        BackgroundCalls::new(
            delay,
            mode,
            || current_subagent_id().is_none(),
            || {
                let interrupt = crate::runtime::active_interrupt();
                Box::pin(async move {
                    if let Some(interrupt) = interrupt {
                        interrupt.until(std::future::pending::<()>()).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                })
            },
            move |name, call, work| {
                let id = match managed_sessions::random_session_id() {
                    Ok(id) => id,
                    Err(error) => {
                        return ToolOutput::error(format!("Cannot create an MCP task ID: {error}"));
                    }
                };
                let remote_id = call.server_task_id();
                let task = McpTask {
                    question: TaskQuestion::new(call.clone()),
                    call,
                    tool_use_id: noa_code_agent::active_tool_use_id(),
                    file: storage.as_ref().map(|storage| storage.task(id.clone())),
                };
                task.save(&name);
                tasks.adopt_mcp_task(id.clone(), name, task, work);
                if let Some(remote_id) = remote_id {
                    ToolOutput::ok(format!("MCP server accepted task {remote_id}. Background task ID: {id}. A task notification will deliver the result."))
                        .with_response(json!({"task_id":id,"mcp_task_id":remote_id}))
                } else {
                    ToolOutput::ok(format!("MCP call running in the background. Task ID: {id}. A task notification will deliver the result."))
                        .with_response(json!({"task_id":id}))
                }
            },
        )
    }

    pub(crate) fn restore_mcp_tasks(
        &self,
        journal: &noa_code_agent::SessionJournal,
        history: &[noa_code_core::Message],
        connections: &crate::mcp::Connections,
        terminal: Option<bool>,
        channel: tui::notification_channel::NotificationChannel,
    ) {
        let saved = McpTaskStore::for_session(journal)
            .and_then(|store| store.map_or_else(|| Ok(Vec::new()), |store| store.load(history)));
        let saved = match saved {
            Ok(saved) => saved,
            Err(error) => {
                eprintln!("Cannot load MCP tasks for resume: {error}");
                return;
            }
        };
        self.follow_saved_mcp_tasks(saved, connections, terminal, channel);
    }

    pub(crate) fn follow_saved_mcp_tasks(
        &self,
        saved: Vec<mcp_tasks::SavedTask>,
        connections: &crate::mcp::Connections,
        terminal: Option<bool>,
        channel: tui::notification_channel::NotificationChannel,
    ) {
        for saved in saved {
            let id = saved.id.clone();
            {
                let data = self.0.data.lock().expect("background tasks");
                if data.running.contains_key(&id) || data.mcp_deliveries.contains_key(&id) {
                    continue;
                }
            }
            let name = saved.tool.clone();
            let call = RunningTool::restored(saved.handle.clone());
            let task = McpTask {
                question: TaskQuestion::new(call.clone()),
                call: call.clone(),
                tool_use_id: saved.tool_use_id.clone(),
                file: saved.file.clone(),
            };
            let tracking = Box::pin(saved.follow(connections.clone(), call));
            let work = Box::pin(crate::mcp::elicitation::with_terminal(
                terminal, channel, tracking,
            ));
            self.adopt_mcp_task(id, name, task, work);
        }
    }

    pub(crate) fn restore_carried_mcp_tasks(
        &self,
        carried: Vec<mcp_tasks::Carried>,
        connections: &crate::mcp::Connections,
        terminal: Option<bool>,
        channel: tui::notification_channel::NotificationChannel,
    ) {
        let mut follow = Vec::new();
        {
            let mut data = self.0.data.lock().expect("background tasks");
            for carried in carried {
                match carried {
                    mcp_tasks::Carried::Follow(saved) => follow.push(saved),
                    mcp_tasks::Carried::Complete { id, text, file } => {
                        if let Some(file) = file {
                            data.mcp_deliveries.insert(id, file);
                        }
                        data.notifications.push(Notification {
                            text,
                            wake_model: true,
                            child_shell: None,
                            kind: NotificationKind::Completion,
                            receipt: None,
                        });
                    }
                }
            }
        }
        self.follow_saved_mcp_tasks(follow, connections, terminal, channel);
        self.0.changed.notify_waiters();
    }

    fn adopt_mcp_task(&self, id: String, name: String, task: McpTask, work: BackgroundWork) {
        let (reporter, task_id, tool_name, progress) =
            (self.clone(), id.clone(), name.clone(), task.clone());
        let question = task.question.clone();
        let work = crate::mcp::elicitation::retain_terminal(question.scope(async move {
            reporter
                .mcp_progress(task_id, tool_name, progress, work)
                .await
        }));
        self.adopt_process(
            id,
            name,
            Interrupt::default(),
            Kind::Mcp,
            ProcessOutput {
                file: None,
                shell_process: None,
                carried_ancestry: Vec::new(),
                mcp: Some(task),
                session_owned: false,
            },
            work,
        );
    }

    async fn mcp_progress(
        &self,
        id: String,
        name: String,
        task: McpTask,
        work: impl Future<Output = ToolOutput>,
    ) -> ToolOutput {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut previous = None;
        let mut wait_to_save = task
            .file
            .as_ref()
            .is_some_and(|file| !file.awaiting_delivery());
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                result = &mut work => {
                    if wait_to_save {
                        task.save(&name);
                    }
                    return result;
                }
                _ = task.call.until_persistent_task(), if wait_to_save => {
                    task.save(&name);
                    wait_to_save = false;
                }
                _ = tick.tick() => {
                    let progress = task.call.progress();
                    if previous == progress {
                        continue;
                    }
                    previous = progress;
                    let mut event = json!({
                        "type":"system", "subtype":"task_progress", "task_id":id,
                        "description":name, "summary":previous,
                        "usage":{"total_tokens":0,"tool_uses":1,"duration_ms":task.call.elapsed().as_millis()},
                    });
                    if let Some(id) = &task.tool_use_id {
                        event["tool_use_id"] = json!(id);
                    }
                    self.0.data.lock().expect("background tasks").events.push(Event::Progress(event));
                    self.0.changed.notify_waiters();
                }
            }
        }
    }

    pub(crate) fn prepare_mcp_deliveries(
        &self,
        message: &Message,
        log: &dyn MessageLog,
    ) -> io::Result<()> {
        let data = self.0.data.lock().expect("background tasks");
        let mut files = mcp_delivery_ids(message).filter_map(|id| data.mcp_deliveries.get(id));
        let Some(first) = files.next() else {
            return Ok(());
        };
        if let Some(position) = log.session_log_position()? {
            for file in std::iter::once(first).chain(files) {
                file.prepare_delivery(&position)?;
            }
        }
        Ok(())
    }

    pub(crate) fn confirm_mcp_deliveries(&self, message: &Message) {
        let mut data = self.0.data.lock().expect("background tasks");
        for id in mcp_delivery_ids(message) {
            if let Some(file) = data.mcp_deliveries.remove(id)
                && let Err(error) = file.remove()
            {
                eprintln!("Cannot clear the delivered MCP task: {error}");
            }
        }
    }

    pub(crate) fn mcp_tasks(&self) -> Vec<McpTaskView> {
        self.0
            .data
            .lock()
            .expect("background tasks")
            .running
            .values()
            .filter_map(|job| {
                let task = job.mcp.as_ref()?;
                Some(McpTaskView {
                    id: job.id.clone(),
                    label: job.label.clone(),
                    call: task.call.clone(),
                    question: task.question.clone(),
                    stopping: job.interrupt.requested(),
                })
            })
            .collect()
    }

    pub(crate) fn reopen_mcp_question(&self, target: &str) -> Result<(), &'static str> {
        let id = managed_sessions::parse_session_id(target).ok();
        let data = self.0.data.lock().expect("background tasks");
        let mut jobs = data.running.values().filter(|job| {
            job.mcp.is_some()
                && !job.interrupt.requested()
                && id.as_deref().map_or(job.label == target, |id| job.id == id)
        });
        let Some(job) = jobs.next() else {
            return Err("No running MCP task has that ID or name.");
        };
        if jobs.next().is_some() {
            return Err("Several MCP tasks have that name. Use a task ID.");
        }
        if job.mcp.as_ref().is_some_and(|task| task.question.reopen()) {
            Ok(())
        } else {
            Err("That MCP task has no deferred question.")
        }
    }

    pub(crate) async fn prepare_mcp_session_switch(&self) {
        self.stop_for_conversation_change(McpCleanup::Switch).await;
    }

    pub(crate) fn mcp_session_handoff(&self) -> io::Result<Vec<Value>> {
        let data = self.0.data.lock().expect("background tasks");
        let mut records = Vec::new();
        for job in data
            .running
            .values()
            .filter(|job| job.child_shell.is_none() && !job.interrupt.requested())
        {
            let Some(task) = job.mcp.as_ref().filter(|task| !task.call.detached()) else {
                continue;
            };
            let Some(handle) = task.call.persistent_task() else {
                continue;
            };
            task.save(&job.description);
            let origin = task
                .file
                .as_ref()
                .filter(|file| file.awaiting_delivery())
                .map(McpTaskFile::handoff_origin)
                .transpose()?;
            records.push(if let Some(origin) = origin {
                json!({"id":job.id,"origin":origin})
            } else {
                json!({"id":job.id,"tool":job.description,"tool_use_id":task.tool_use_id,
                    "server":handle.server,"task_id":handle.id,"connection":handle.connection})
            });
        }
        let mut queued = BTreeSet::new();
        for notice in data
            .notifications
            .iter()
            .filter(|notice| notice.child_shell.is_none())
        {
            let Some(id) = mcp_tasks::delivered_id(&notice.text) else {
                continue;
            };
            let origin = data
                .mcp_deliveries
                .get(id)
                .map(McpTaskFile::handoff_origin)
                .transpose()?;
            records.push(json!({"id":id,"result":notice.text,"origin":origin}));
            queued.insert(id);
        }
        for (id, file) in &data.mcp_deliveries {
            if !queued.contains(id.as_str()) {
                records.push(json!({"id":id,"origin":file.handoff_origin()?}));
            }
        }
        Ok(records)
    }
}
