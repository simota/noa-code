use super::*;

impl Terminal {
    pub fn reset_conversation(&mut self) {
        if let Some(links) = &self.footer_links {
            links.clear();
        }
        if let Some(advisor) = &self.advisor_availability {
            advisor.reset_pairing();
        }
        self.prompt_suggestion.dismiss();
        self.plain.reset_history();
        if self.diff_workspace.is_some()
            && let Some(input) = self.goal_worker_input.as_deref()
            && let Err(error) = review::attached::set_workspace_edited(input, false)
        {
            eprintln!("Cannot reset the workspace edit state: {error}");
        }
        self.goal = goal::Session::default();
        if let Some(output) = &mut self.structured_output {
            output.goal_started_at(None);
        }
        self.model_cache.clear();
        if let Some(hooks) = &self.model_switch_hooks {
            hooks.record_usage(None);
        }
        self.mcp_search = crate::mcp::search::Session::default();
        self.peer_batch_remaining = peer_messaging::MAX_ACCEPTED;
        self.mcp_omissions_context.clear();
        self.session_start_context.clear();
        self.async_hook_context.clear();
        self.file_read_state.clear();
        if let Some(history) = &self.file_rewind {
            history.clear();
        }
        self.pending_checkpoint = None;
        self.verification = None;
        self.clear_context_usage();
        self.end_response();
    }

    pub(crate) fn restore_advisor_pairing(&self, context: &SessionContext) {
        if context.advisor_pairing_rejected
            && let Some(advisor) = &self.advisor_availability
        {
            advisor.restore_pairing_rejection();
        }
    }

    pub(super) fn save_advisor_pairing(
        &self,
        journal: &mut SessionJournal,
    ) -> Result<(), ModelError> {
        if self
            .advisor_availability
            .as_ref()
            .is_some_and(|advisor| advisor.pairing_rejected())
        {
            journal
                .record_advisor_pairing_rejection()
                .map_err(|error| {
                    ModelError::Protocol(format!("cannot save the Advisor pairing state: {error}"))
                })?;
        }
        Ok(())
    }

    pub(crate) fn goal_started_at(&self, settings: &crate::settings::Settings) -> Option<Instant> {
        self.goal
            .started_at()
            .filter(|_| self.slash_commands && settings.allows_session_goal())
    }

    pub(crate) fn publish_goal(&mut self, settings: &crate::settings::Settings) {
        if let Some(output) = &mut self.structured_output {
            let started = self
                .goal
                .started_unix_ms()
                .filter(|_| self.slash_commands && settings.allows_session_goal());
            output.goal_started_at(started);
        }
    }

    pub(crate) fn goal_idle_allowed(&self, settings: &crate::settings::Settings) -> bool {
        self.slash_commands
            && settings.allows_session_goal()
            && !self.background.spend().exhausted()
    }

    pub(crate) fn clear_running_goal(
        &mut self,
        journal: Option<&mut dyn MessageLog>,
    ) -> std::io::Result<()> {
        if self.goal.clear_requested() {
            let report = self.goal.clear(journal)?;
            if let Some(output) = &mut self.structured_output {
                output.goal_started_at(None);
            }
            self.on_tool_notice(goal::notice(report));
        }
        Ok(())
    }

    pub(crate) fn pause_goal_for_attachment(&mut self, error: &io::Error) {
        self.goal.pause_idle();
        self.on_tool_notice(goal::notice(format!(
            "Goal paused: cannot check the terminal attachment ({error})."
        )));
    }

    pub(crate) fn clear_web_search_limit(&mut self) {
        if !self.background.has_running_agents()
            && let Some(limit) = &mut self.web_search_limit
        {
            limit.clear();
        }
    }

    pub(crate) fn restore_file_reads(&self, context: &SessionContext) -> std::io::Result<()> {
        if let Some(snapshot) = context.file_reads.as_deref() {
            self.file_read_state.restore_snapshot(snapshot)?;
        }
        Ok(())
    }

    pub(crate) fn apply_session_start_context(
        &mut self,
        context: Vec<String>,
        notices: Vec<Value>,
        reload_skills: bool,
        files: &noa_code_tools::ContextFiles,
    ) {
        if reload_skills {
            files.reload_skills();
        }
        self.session_start_context.extend(context);
        for notice in notices {
            if let Some(output) = &mut self.structured_output {
                output.event(notice);
            } else if let Some(content) = notice["content"].as_str() {
                eprintln!("{}", tui::safe_text(content));
            }
        }
    }

    pub(crate) fn prepare_async_hook_context(&mut self, prompt_id: Option<&str>) {
        self.async_hook_context
            .extend(self.background.take_async_hook_context(prompt_id));
    }
}
