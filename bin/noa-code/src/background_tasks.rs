use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use approvals::{ActiveApproval, QueuedApproval};
use mcp_work::McpTask;
use noa_code_agent::{Interrupt, RecordedUsage};
use noa_code_core::ToolOutput;
use noa_code_tools::SkillOrigin;
use plugin_progress::PluginInstallStatus;
use serde_json::Value;
use shells::ChildShell;
use team_inbox::Inbox;
use team_storage::TeamStorage;
use teammates::{Teammate, TeammatePrompt};
use tokio::sync::Notify;

use crate::mcp::tasks as mcp_tasks;
use crate::mcp::tasks::TaskFile as McpTaskFile;
use crate::shell_mode::process as shell_process;
use crate::tui::permission_notifications::PermissionNotifications;
use crate::{team_panes, tui};

pub(crate) mod agent_handoff;
mod approvals;
mod async_hooks;
mod commands;
mod finish;
mod foreground;
mod handoff;
mod job;
mod launch;
mod lifecycle;
mod mail;
mod mcp_work;
mod memory_pressure;
mod notifications;
mod plugin_progress;
mod progress;
mod shells;
mod status;
mod team_inbox;
mod team_messages;
mod team_plans;
mod team_session;
mod team_storage;
mod teammates;

pub(crate) use approvals::active_approval;
pub(crate) use async_hooks::{AsyncHookContext, AsyncHookResult, HookText};
pub use commands::Command;
pub(crate) use handoff::{CarriedTeam, Handoff};
pub(crate) use mcp_work::McpTaskView;
pub use notifications::PrintWork;
pub(crate) use progress::{AgentProgressSummaryPolicy, WorkerCheckinSchedule};
pub(crate) use status::{SubagentTask, TaskTranscript};
pub(crate) use team_session::{pane_directory, write_pane_message};
pub(crate) use teammates::{CarriedTeammate, TeammateRevival};

#[derive(Clone, Default)]
pub struct Tasks(Arc<State>);

#[derive(Default)]
struct State {
    data: Mutex<Data>,
    run: Option<PathBuf>,
    pull_requests: tokio::sync::Mutex<crate::background_sessions::pull_requests::Tracker>,
    branch_refresh: Arc<Notify>,
    changed: Notify,
    permission: Notify,
    permission_notifications: Mutex<Weak<PermissionNotifications>>,
    spend: crate::usage_view::Spend,
    schedules: crate::scheduled_tasks::Scheduler,
    checklist: crate::task_list::Board,
    team: Mutex<TeamSession>,
    plugin_install: Mutex<PluginInstallStatus>,
    plugin_update: AtomicBool,
    pressure_reap_disabled: AtomicBool,
}

#[derive(Default)]
struct TeamSession {
    root: Option<PathBuf>,
    storage: Option<TeamStorage>,
    watcher: Option<tokio::task::AbortHandle>,
    display: Option<(team_panes::Mode, PathBuf)>,
    offering: bool,
}

#[derive(Default)]
struct Data {
    running: BTreeMap<String, Job>,
    confirm_agent_stop: Option<std::time::Instant>,
    async_hooks: BTreeMap<usize, (Interrupt, bool)>,
    hook_session: Option<String>,
    async_hook_context: Vec<AsyncHookContext>,
    foreground_agents: BTreeMap<String, ForegroundAgent>,
    inline_subagents: Arc<AtomicUsize>,
    teammates: BTreeMap<String, String>,
    finished: VecDeque<Finished>,
    events: Vec<Event>,
    notifications: Vec<Notification>,
    mcp_deliveries: BTreeMap<String, McpTaskFile>,
    approvals: VecDeque<QueuedApproval>,
    progress_summary_policy: AgentProgressSummaryPolicy,
}

struct ForegroundAgent {
    job: Job,
    promote: Interrupt,
    depth: usize,
}

impl Data {
    fn has_running_agents(&self) -> bool {
        self.running.values().any(|job| job.kind == Kind::Agent)
    }

    fn check_subagent_limit(&self, limit: Option<usize>, teammate: bool) -> Result<(), ToolOutput> {
        let Some(limit) = limit else {
            return Ok(());
        };
        let running = self
            .running
            .values()
            .filter(|job| job.kind == Kind::Agent && job.is_teammate() == teammate)
            .count();
        let occupied = if teammate {
            running
        } else {
            running
                + self.inline_subagents.load(Ordering::Acquire)
                + self
                    .foreground_agents
                    .values()
                    .filter(|agent| !agent.job.backgrounded.load(Ordering::Acquire))
                    .count()
        };
        if occupied >= limit {
            return Err(ToolOutput::error(
                "Concurrent subagent limit reached. Wait for a running subagent to finish before spawning another.",
            ));
        }
        Ok(())
    }

    fn has_report(&self) -> bool {
        self.notifications
            .iter()
            .any(|notice| notice.child_shell.is_none() && notice.wake_model)
    }

    fn can_wake(&self, stop: Option<&noa_code_core::StopReason>) -> bool {
        match stop {
            Some(noa_code_core::StopReason::EndTurn) => self.has_report(),
            None => self.notifications.iter().any(|notice| {
                notice.kind == NotificationKind::HookRewake
                    || notice.child_shell.is_none()
                        && mcp_tasks::delivered_id(&notice.text).is_some()
            }),
            _ => false,
        }
    }
}

#[derive(Clone)]
pub struct Job {
    pub id: String,
    pub interrupt: Interrupt,
    label: String,
    description: String,
    pub(crate) agent_type: String,
    name: Option<String>,
    ancestors: Vec<String>,
    skill: Option<SkillOrigin>,
    mailbox: Arc<Mailbox>,
    kind: Kind,
    backgrounded: Arc<AtomicBool>,
    teammate: Option<Arc<Teammate>>,
    subagent: Option<LiveSubagent>,
    output_path: Option<PathBuf>,
    child_shell: Option<Arc<ChildShell>>,
    shell_process: Option<Arc<shell_process::Runner>>,
    mcp: Option<McpTask>,
    pub(crate) handoff: Option<Arc<agent_handoff::Control>>,
}

#[derive(Clone)]
struct LiveSubagent {
    transcript: tui::transcript::Live,
    stop: Arc<Mutex<SubagentStop>>,
}

impl Default for LiveSubagent {
    fn default() -> Self {
        Self {
            transcript: tui::transcript::Live::subagent(),
            stop: Default::default(),
        }
    }
}

#[derive(Default)]
enum SubagentStop {
    #[default]
    Running,
    UserStopped,
    Finished,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Agent,
    Shell { respond: bool },
    Monitor,
    Mcp,
}

#[derive(Clone, Copy)]
enum McpCleanup {
    Cancel,
    Detach,
    Keep,
    Switch,
}

struct Notification {
    text: String,
    wake_model: bool,
    child_shell: Option<Arc<ChildShell>>,
    kind: NotificationKind,
    receipt: Option<String>,
}

impl Notification {
    fn belongs_to(&self, owner: Option<&Arc<ChildShell>>) -> bool {
        match (self.child_shell.as_ref(), owner) {
            (None, None) => true,
            (Some(first), Some(second)) => Arc::ptr_eq(first, second),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NotificationKind {
    Completion,
    TeamPlan,
    HookRewake,
    MonitorLine,
    MonitorOverflow,
    MonitorCompletion,
}

tokio::task_local! {
    pub static CHILD_SHELL: Arc<ChildShell>;
    static ACTIVE_APPROVAL: ActiveApproval;
}

pub(crate) fn current_subagent_id() -> Option<String> {
    CHILD_SHELL
        .try_with(|owner| owner.ancestors.last().cloned())
        .ok()
        .flatten()
}

pub(crate) fn current_teammate_name() -> Option<String> {
    CHILD_SHELL
        .try_with(|owner| owner.teammate.clone())
        .ok()
        .flatten()
}

pub(crate) fn launch_ancestors(known: &[String]) -> Vec<String> {
    CHILD_SHELL
        .try_with(|owner| owner.ancestors.clone())
        .ok()
        .filter(|ancestors| ancestors.starts_with(known))
        .unwrap_or_else(|| known.to_vec())
}

struct Mailbox {
    state: Mutex<MailState>,
    finished: Notify,
    received: Notify,
    inbox: Option<Inbox>,
}

#[derive(Clone)]
struct QueuedMessage {
    text: String,
    receipt: Option<String>,
}

enum MailState {
    Accepting {
        messages: Vec<QueuedMessage>,
        prompts: VecDeque<TeammatePrompt>,
        shutdown_request: Option<String>,
    },
    ShuttingDown(usize),
    Transferring(Box<MailState>),
    Closing,
    Finished,
}

impl MailState {
    fn open() -> Self {
        Self::Accepting {
            messages: Vec::new(),
            prompts: VecDeque::new(),
            shutdown_request: None,
        }
    }

    fn portable(&self, teammate: bool) -> bool {
        matches!(self, Self::Accepting { messages, prompts, .. }
            if teammate || messages.is_empty() && prompts.is_empty())
    }
}

pub struct Spawn {
    pub id: String,
    pub description: String,
    pub name: Option<String>,
    pub agent_type: String,
    pub ancestors: Vec<String>,
    pub depth: usize,
    pub limit: Option<usize>,
    pub transcript: Option<PathBuf>,
    pub skill: Option<SkillOrigin>,
}

pub enum Event {
    Started(Value),
    Progress(Value),
    Finished { sdk: Value },
    MonitorActivity,
    HookRewake,
    TeamMail,
    PluginNotice(String),
    PluginInstallReady,
}

struct Finished {
    id: String,
    label: String,
    status: &'static str,
    report: String,
    transcript: PathBuf,
    kind: Kind,
    subagent_transcript: Option<tui::transcript::Live>,
}

impl Tasks {
    pub fn with_budget(limit: Option<f64>, run: Option<PathBuf>) -> Self {
        Self(Arc::new(State {
            spend: crate::usage_view::Spend::with_limit(limit),
            run,
            ..State::default()
        }))
    }

    pub(crate) fn configure_permission_notifications(
        &self,
        notifications: &Arc<PermissionNotifications>,
    ) {
        *self
            .0
            .permission_notifications
            .lock()
            .expect("permission notifications") = Arc::downgrade(notifications);
    }

    pub(crate) fn run_directory(&self) -> Option<&std::path::Path> {
        self.0.run.as_deref()
    }

    pub(crate) fn pull_requests(
        &self,
    ) -> &tokio::sync::Mutex<crate::background_sessions::pull_requests::Tracker> {
        &self.0.pull_requests
    }

    pub(crate) fn branch_refresh(&self) -> &Arc<Notify> {
        &self.0.branch_refresh
    }

    pub(crate) fn refresh_branch_after(&self, command: &str) {
        if crate::background_sessions::pull_requests::changes_branch_status(command) {
            self.0.branch_refresh.notify_one();
        }
    }

    pub fn spend(&self) -> &crate::usage_view::Spend {
        &self.0.spend
    }

    pub fn schedules(&self) -> &crate::scheduled_tasks::Scheduler {
        &self.0.schedules
    }

    pub fn checklist(&self) -> &crate::task_list::Board {
        &self.0.checklist
    }

    pub fn record_usage(&self, usage: &RecordedUsage) {
        if self.spend().record(usage) {
            self.cancel(McpCleanup::Cancel);
            self.0.changed.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests;
