use std::io;
use std::sync::Arc;

use noa_code_agent::SharedTool;
use noa_code_core::{Tool, ToolContext, ToolOutput};
use serde_json::Value;

use crate::managed_sessions::random_session_id;
use crate::{background_tasks, settings, shutdown, tui};

use super::followups::Followups;

mod conversation;
mod resumes;

pub(crate) use conversation::ConversationFork;
pub(super) use conversation::ForkResumeContext;
pub(super) use resumes::{
    ForkAction, ForkCheckout, ForkResumes, ForkRun, ForkWorktree, cancelled_fork,
    cancelled_subagent,
};

#[derive(Default)]
pub(crate) struct ConversationForks {
    pub(super) agent_view: bool,
    pub(super) enabled: bool,
    pub(super) tools: Vec<SharedTool>,
    pub(super) shutdown: Option<shutdown::Recording>,
    pub(super) resumes: Arc<ForkResumes>,
    pub(crate) capture_parent: bool,
}

impl ConversationForks {
    pub(crate) fn new(
        settings: &settings::Settings,
        interactive: bool,
        tools: &mut Vec<Box<dyn Tool>>,
        shutdown: shutdown::Recording,
        followups: &Followups,
    ) -> Self {
        let model_enabled = settings.model_forks_enabled();
        let enabled = interactive && settings.background_tasks_enabled() || model_enabled;
        let capture_parent = model_enabled
            || settings.background_tasks_enabled()
                && tools.iter().any(|tool| tool.spec().name == "SendMessage");
        let mut shared = Vec::new();
        if enabled || capture_parent {
            shared.extend(std::mem::take(tools).into_iter().map(|tool| {
                tool.shared_tool()
                    .map_or_else(|| SharedTool::from(tool), SharedTool::from)
            }));
            tools.extend(
                shared
                    .iter()
                    .cloned()
                    .map(|tool| Box::new(tool) as Box<dyn Tool>),
            );
        }
        let resumes = Arc::new(ForkResumes::default());
        *followups.forks.lock().expect("conversation forks") = Arc::downgrade(&resumes);
        Self {
            agent_view: settings.agent_view_enabled(),
            enabled,
            tools: shared,
            shutdown: Some(shutdown),
            resumes,
            capture_parent,
        }
    }

    pub(crate) fn command<'text>(
        &self,
        text: &'text str,
    ) -> Option<Result<&'text str, &'static str>> {
        match tui::split_command(text) {
            ("/subtask", prompt) if self.agent_view => Some(Ok(prompt)),
            ("/subtask", _) => Some(Err("/subtask requires agent view. Use /fork <prompt>.")),
            ("/fork", prompt) if !self.agent_view => Some(Ok(prompt)),
            _ => None,
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn tools(&self) -> impl Iterator<Item = Box<dyn Tool>> + '_ {
        self.tools.iter().cloned().map(conversation_fork_tool)
    }

    pub(crate) fn launch(
        &self,
        fork: ConversationFork,
        prompt: String,
        tasks: &background_tasks::Tasks,
        followups: &Followups,
    ) -> io::Result<ToolOutput> {
        if !self.enabled {
            return Ok(ToolOutput::error(
                "Conversation forks require background tasks.",
            ));
        }
        let description = prompt.chars().take(72).collect();
        self.start(
            ForkRun {
                conversation: fork,
                description,
                name: None,
                store: followups.store(),
                checkout: None,
                user_stopped: false,
            },
            prompt,
            tasks,
            None,
            None,
        )
    }

    pub(super) fn start(
        &self,
        fork: ForkRun,
        prompt: String,
        tasks: &background_tasks::Tasks,
        worktree: Option<ForkWorktree>,
        limit: Option<usize>,
    ) -> io::Result<ToolOutput> {
        if tasks.spend().exhausted() {
            return Ok(ToolOutput::error(noa_code_agent::BUDGET_LIMIT_REACHED));
        }
        let id = random_session_id()?;
        let spec = fork.spawn(id, limit);
        let child_tasks = tasks.clone();
        let shutdown = self.shutdown.clone();
        let resumes = self.resumes.clone();
        Ok(tasks.launch(spec, move |job| {
            Box::pin(fork.run(
                prompt,
                job,
                (child_tasks, shutdown, resumes),
                ForkAction::Start(worktree),
            ))
        }))
    }
}

pub(super) fn conversation_fork_tool(tool: SharedTool) -> Box<dyn Tool> {
    if is_parent_only_fork_tool(&tool.spec().name) {
        Box::new(ParentOnlyTool(tool))
    } else {
        Box::new(tool)
    }
}

pub(super) fn is_parent_only_fork_tool(name: &str) -> bool {
    matches!(
        name,
        "Agent" | "EndConversation" | "EnterPlanMode" | "ExitPlanMode" | crate::brief::NAME
    )
}

struct ParentOnlyTool(SharedTool);

#[noa_code_core::async_trait]
impl Tool for ParentOnlyTool {
    fn spec(&self) -> noa_code_core::ToolSpec {
        self.0.spec()
    }

    fn available(&self) -> bool {
        self.0.available()
    }

    fn requires_serial_execution(&self) -> bool {
        self.0.requires_serial_execution()
    }

    fn must_be_called_alone(&self) -> bool {
        self.0.must_be_called_alone()
    }

    async fn run(&self, _: Value, _: &ToolContext) -> ToolOutput {
        ToolOutput::rejected("This tool can only run in the parent conversation.")
    }
}
