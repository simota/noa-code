use super::*;

pub struct Terminal {
    pub reporter: Reporter,
    pub(crate) goal: goal::Session,
    pub(crate) goal_worker_input: Option<std::path::PathBuf>,
    pub slash_commands: bool,
    pub(crate) turn_pause: Option<Interrupt>,
    pub(crate) pending_inputs:
        Option<(tui::PendingInputs, crate::settings::DirectorySettings, bool)>,
    pub(crate) worker_turn_queue: Option<crate::print_input::TurnQueue>,
    pub(super) verification: Option<ToolOutput>,
    pub(crate) review_fix: bool,
    pub(super) rich: bool,
    pub(super) usage: bool,
    pub(super) final_only: bool,
    pub(crate) verbose_display: bool,
    pub(crate) verbose_output: crate::settings::VerboseOutput,
    pub(super) display_turn: Option<DisplayTurn>,
    pub(super) last_user_message: Option<String>,
    pub structured_output: Option<print_output::Output>,
    pub structured_answer: Option<Value>,
    pub(super) invalid_structured_answer: bool,
    pub(super) structured_failures: usize,
    pub(crate) structured_attempts: usize,
    pub(crate) switch_models_on_flag: Option<bool>,
    pub(crate) refusal_model: Option<String>,
    pub(crate) cost_warnings: bool,
    pub(super) latest_usage: Option<TokenUsage>,
    pub(super) response_open: bool,
    pub response_line: tui::ResponseLine,
    pub(crate) footer_links: Option<tui::footer_links::Shared>,
    pub(super) advisor_call: Option<String>,
    pub(crate) advisor_availability: Option<noa_code_anthropic::AdvisorAvailability>,
    pub side_context: Option<side_questions::WorkingContext>,
    pub background: background_tasks::Tasks,
    pub live_background: bool,
    pub file_rewind: Option<print_input::FileRewind>,
    pub request_models: Arc<RwLock<Option<Arc<RequestModels>>>>,
    pub(crate) queued_request_models: crate::model_controls::PendingEffortSlot,
    pub(crate) model_cache: crate::model_controls::ModelCache,
    pub(crate) model_switch_hooks: Option<crate::model_switch_hooks::ModelSwitchHooks>,
    pub(crate) model_diagnostics: Option<Arc<crate::model_diagnostics::ModelDiagnostics>>,
    pub live_context: Option<context_view::Live>,
    pub(crate) file_read_state: ReadState,
    pub(super) file_read_window: Option<(u32, bool)>,
    pub tool_hooks: Option<crate::sdk_hooks::ToolHooks>,
    pub(super) session_start_context: Vec<String>,
    pub(super) async_hook_context: Vec<background_tasks::AsyncHookContext>,
    pub compaction_hooks: Option<CompactionHooks>,
    pub(crate) agent_tools: Option<Box<crate::tool_selection::Selection>>,
    pub(super) idle_model: Option<IdleModel>,
    pub(super) idle_request: Option<IdleRequest>,
    pub(super) suggest_prompt: bool,
    pub(super) prompt_prediction: Option<Box<crate::prompt_suggestions::Prediction>>,
    pub(crate) session_title: Option<Box<crate::session_title::Turn>>,
    pub(crate) prompt_suggestion: crate::prompt_suggestions::Draft,
    pub(crate) idle_prompt: Option<tui::IdlePrompt>,
    pub(crate) plain: tui::plain::Composer,
    pub transcript: Option<tui::transcript::Live>,
    pub(crate) working_status: Option<tui::WorkingStatus>,
    pub(crate) diff_workspace: Option<(
        Arc<review::comparison::Workspace>,
        Arc<noa_code_tools::PermissionRules>,
    )>,
    pub mcp: Option<crate::mcp::Connections>,
    pub(super) peer_batch_remaining: usize,
    pub(super) mcp_omissions_context: String,
    pub(crate) ide: Option<crate::ide::Session>,
    pub(crate) usage_skills: Option<Box<noa_code_tools::ContextFiles>>,
    pub(crate) git_snapshot_rules: Option<Arc<noa_code_tools::PermissionRules>>,
    pub(crate) pr_url_template: Option<Box<str>>,
    pub(crate) mcp_search: crate::mcp::search::Session,
    pub(crate) web_search_limit: Option<crate::web_tools::SearchLimit>,
    pub(super) pending_checkpoint: Option<FileCheckpointRef>,
    pub(super) turn_started: Option<Instant>,
    pub(super) pending_calls: std::collections::VecDeque<(String, String)>,
    pub(super) failure_shown: bool,
    pub(super) retry_shown: Option<String>,
    pub(super) last_line: LastLine,
    pub(super) turns_shown: usize,
    pub(crate) telemetry: crate::telemetry::Telemetry,
    pub(crate) telemetry_api_base: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum LastLine {
    Other,
    Response,
    ToolCall,
    ToolResult,
}

impl Terminal {
    pub fn new(
        rich: bool,
        usage: bool,
        final_only: bool,
        structured_output: Option<print_output::Output>,
    ) -> Self {
        Self {
            reporter: Reporter::from_env(),
            goal_worker_input: None,
            slash_commands: true,
            turn_pause: None,
            pending_inputs: None,
            worker_turn_queue: None,
            verification: None,
            review_fix: false,
            rich,
            usage,
            final_only,
            verbose_display: false,
            verbose_output: Default::default(),
            display_turn: None,
            last_user_message: None,
            structured_output,
            structured_answer: None,
            invalid_structured_answer: false,
            structured_failures: 0,
            structured_attempts: crate::settings::DEFAULT_STRUCTURED_OUTPUT_ATTEMPTS,
            switch_models_on_flag: None,
            refusal_model: None,
            cost_warnings: true,
            latest_usage: None,
            response_open: false,
            response_line: if rich {
                tui::ResponseLine::markdown()
            } else {
                tui::ResponseLine::default()
            },
            footer_links: None,
            advisor_call: None,
            advisor_availability: None,
            side_context: None,
            background: background_tasks::Tasks::default(),
            live_background: false,
            file_rewind: None,
            request_models: Arc::default(),
            queued_request_models: Arc::default(),
            model_cache: crate::model_controls::ModelCache::default(),
            model_switch_hooks: None,
            model_diagnostics: None,
            live_context: None,
            file_read_state: ReadState::default(),
            file_read_window: None,
            tool_hooks: None,
            session_start_context: Vec::new(),
            async_hook_context: Vec::new(),
            compaction_hooks: None,
            agent_tools: None,
            idle_model: None,
            idle_request: None,
            suggest_prompt: false,
            prompt_prediction: None,
            session_title: None,
            prompt_suggestion: Default::default(),
            idle_prompt: None,
            plain: tui::plain::Composer::default(),
            transcript: None,
            working_status: None,
            diff_workspace: None,
            mcp: None,
            peer_batch_remaining: peer_messaging::MAX_ACCEPTED,
            mcp_omissions_context: String::new(),
            ide: None,
            usage_skills: None,
            git_snapshot_rules: None,
            pr_url_template: None,
            mcp_search: crate::mcp::search::Session::default(),
            web_search_limit: None,
            pending_checkpoint: None,
            turn_started: None,
            pending_calls: std::collections::VecDeque::new(),
            failure_shown: false,
            retry_shown: None,
            last_line: LastLine::Other,
            turns_shown: 0,
            goal: goal::Session::default(),
            telemetry: crate::telemetry::Telemetry::disabled(),
            telemetry_api_base: None,
        }
    }

    pub fn latest_usage(&self) -> Option<TokenUsage> {
        self.latest_usage.clone()
    }

    pub(crate) fn set_file_read_window(&mut self, window: u32, anthropic: bool) {
        self.file_read_window = Some((window, anthropic));
        self.file_read_state.set_read_context_tokens(None);
    }

    pub fn mcp_tools(&self) -> Vec<Box<dyn Tool>> {
        let mut tools = self.mcp.as_ref().map_or_else(Vec::new, |connections| {
            self.mcp_search.request_tools(connections)
        });
        if let Some(selection) = &self.agent_tools {
            selection.filter(&mut tools);
        }
        tools
    }

    pub fn clear_context_usage(&mut self) {
        self.latest_usage = None;
        if let Some(status) = &self.working_status {
            status.clear_context();
        }
        self.idle_request = None;
    }

    pub(crate) fn prepare_prompt_suggestions(&mut self, enabled: bool) {
        self.suggest_prompt = enabled;
        self.prompt_prediction = None;
    }

    pub(crate) fn take_prompt_prediction(
        &mut self,
    ) -> Option<Box<crate::prompt_suggestions::Prediction>> {
        self.prompt_prediction.take()
    }

    pub fn is_rich(&self) -> bool {
        self.rich
    }

    pub(crate) async fn ide_report(&self, cwd: &Path, rich: bool, interactive: bool) -> String {
        crate::ide::show(self.ide.as_ref(), cwd, rich, interactive).await
    }
}
