use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};

use noa_code_agent::Interrupt;
use noa_code_core::ToolOutput;
use noa_code_tools::{Approval, ApprovalCountdown, ApprovalRequest, RemovalApproval};
use serde_json::{Value, json};

use super::team_inbox::Inbox;
use super::{ACTIVE_APPROVAL, Job, Tasks};
use crate::tui;
use crate::tui::permission_notifications::PermissionNotification;

#[derive(Clone)]
pub(crate) struct ActiveApproval {
    pub(crate) tasks: Tasks,
    pub(crate) interrupt: Interrupt,
}

pub(crate) fn active_approval() -> Option<ActiveApproval> {
    ACTIVE_APPROVAL.try_with(Clone::clone).ok()
}

pub(super) struct QueuedApproval {
    pub(super) job: Job,
    request: OwnedRequest,
    answer: mpsc::SyncSender<bool>,
    receipt: Option<ApprovalReceipt>,
    notification: Option<PermissionNotification>,
}

struct ApprovalReceipt {
    inbox: Inbox,
    id: String,
}

impl Drop for ApprovalReceipt {
    fn drop(&mut self) {
        self.inbox.mark_read(std::iter::once(self.id.as_str()));
    }
}

enum OwnedRequest {
    Command(String),
    ProtectedPath(PathBuf),
    Tool(&'static str, String),
    McpSkill(String, Option<Arc<AtomicBool>>),
    CriticalRemoval(String, String, RemovalApproval),
    TimedTool(String, Arc<AtomicBool>, ApprovalCountdown),
}

impl From<ApprovalRequest<'_>> for OwnedRequest {
    fn from(request: ApprovalRequest<'_>) -> Self {
        match request {
            ApprovalRequest::Command(command) => Self::Command(command.into()),
            ApprovalRequest::ProtectedPath(path) => Self::ProtectedPath(path.into()),
            ApprovalRequest::Tool { name, target } => Self::Tool(name, target.into()),
            ApprovalRequest::McpSkill { target, remember } => {
                Self::McpSkill(target.into(), remember.cloned())
            }
            ApprovalRequest::CriticalRemoval {
                command,
                reason,
                approval,
            } => Self::CriticalRemoval(command.into(), reason.into(), approval),
            ApprovalRequest::BashWithAuto { command, .. } => Self::Tool("Bash", command.into()),
            ApprovalRequest::TimedTool {
                target,
                timed_out,
                countdown,
            } => Self::TimedTool(target.into(), timed_out.clone(), countdown),
        }
    }
}

impl OwnedRequest {
    fn as_request(&self) -> ApprovalRequest<'_> {
        match self {
            Self::Command(command) => ApprovalRequest::Command(command),
            Self::ProtectedPath(path) => ApprovalRequest::ProtectedPath(path),
            Self::Tool(name, target) => ApprovalRequest::Tool { name, target },
            Self::McpSkill(target, remember) => ApprovalRequest::McpSkill {
                target,
                remember: remember.as_ref(),
            },
            Self::CriticalRemoval(command, reason, approval) => ApprovalRequest::CriticalRemoval {
                command,
                reason,
                approval: *approval,
            },
            Self::TimedTool(target, timed_out, countdown) => ApprovalRequest::TimedTool {
                target,
                timed_out,
                countdown: *countdown,
            },
        }
    }

    fn mailbox_record(&self, agent_id: &str) -> Value {
        let (kind, tool) = match self {
            Self::Command(_) => ("sandbox_override", Some("Bash")),
            Self::ProtectedPath(_) => ("protected_path", None),
            Self::Tool(name, _) => ("tool", Some(*name)),
            Self::McpSkill(..) => ("tool", Some("Skill")),
            Self::CriticalRemoval(..) => ("critical_removal", Some("Bash")),
            Self::TimedTool(_, _, ApprovalCountdown::AutoReview) => ("auto_review", None),
            Self::TimedTool(_, _, ApprovalCountdown::CriticalRemoval) => ("critical_removal", None),
        };
        json!({"type":"permission_request","agent_id":agent_id,"kind":kind,"tool":tool})
    }
}

impl Tasks {
    pub(super) fn request(
        &self,
        job: &Job,
        request: ApprovalRequest<'_>,
    ) -> Result<bool, ToolOutput> {
        let arrived = std::time::Instant::now();
        let (answer, received) = mpsc::sync_channel(1);
        let notifications = self
            .0
            .permission_notifications
            .lock()
            .expect("permission notifications")
            .upgrade();
        let notification =
            notifications.and_then(|context| context.start(arrived, Some(job.interrupt.clone())));
        {
            let mut data = self.0.data.lock().expect("background tasks");
            if job.interrupt.requested() {
                return Ok(false);
            }
            let request = OwnedRequest::from(request);
            let receipt = if job.is_teammate()
                && let Some(inbox) = self.lead_inbox()
            {
                let record = request.mailbox_record(&job.id).to_string();
                let id = inbox.append(job.teammate_name(), &record).map_err(|error| {
                    ToolOutput::rejected(format!(
                        "The permission request could not be delivered to the team lead (mailbox write failed): {error}"
                    ))
                })?;
                Some(ApprovalReceipt { inbox, id })
            } else {
                None
            };
            data.approvals.push_back(QueuedApproval {
                job: job.clone(),
                request,
                answer,
                receipt,
                notification,
            });
        }
        self.0.permission.notify_one();
        Ok(
            tokio::task::block_in_place(|| received.recv().unwrap_or(false))
                && !job.interrupt.requested(),
        )
    }

    pub async fn serve<F: Future>(
        &self,
        approve: Approval,
        interactive: bool,
        keep_running: bool,
        work: F,
    ) -> F::Output {
        let mut work = std::pin::pin!(work);
        loop {
            tokio::select! {
                biased;
                result = &mut work => {
                    if !keep_running {
                        self.cancel_and_wait().await;
                    }
                    return result;
                }
                _ = async {
                    let empty = self.0.data.lock().expect("background tasks").approvals.is_empty();
                    if empty {
                        self.0.permission.notified().await;
                    }
                    tui::wait_for_dialog().await;
                } => self.service_approvals(approve, interactive),
            }
        }
    }

    pub fn service_approvals(&self, approve: Approval, interactive: bool) {
        loop {
            let next = {
                let mut data = self.0.data.lock().expect("background tasks");
                let Some(mut next) = data.approvals.pop_front() else {
                    break;
                };
                drop(next.receipt.take());
                next
            };
            let allow = if interactive && !next.job.interrupt.requested() {
                eprintln!("Background task {}", tui::safe_text(&next.job.label));
                let approval = ActiveApproval {
                    tasks: self.clone(),
                    interrupt: next.job.interrupt.clone(),
                };
                ACTIVE_APPROVAL.sync_scope(approval, || {
                    let read = || approve(next.request.as_request());
                    if next.notification.is_some() {
                        tui::permission_notifications::with_queued(read)
                    } else {
                        read()
                    }
                })
            } else {
                false
            };
            drop(next.notification);
            let _ = next.answer.send(allow);
        }
    }
}
