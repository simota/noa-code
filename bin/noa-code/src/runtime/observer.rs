use super::*;

pub(crate) fn deferred_tool_resume_disabled() -> bool {
    std::env::var_os("CLAUDE_CODE_DISABLE_DEFERRED_TOOL_RESUME").is_some_and(|value| value == "1")
}

impl Observer for Terminal {
    fn finish_after_tool_batch(&self) -> Option<&'static str> {
        (self.structured_answer.is_none() && self.structured_failures >= self.structured_attempts)
            .then_some(StructuredOutput::MISSING)
    }

    fn tool_run_observer(&self) -> Option<noa_code_agent::ToolRunObserver> {
        (tui::screen_reader::enabled() && !self.final_only)
            .then_some(tui::screen_reader::observe_tool_run)
    }

    fn handles_auto_compaction(&self) -> bool {
        self.compaction_hooks.as_ref().is_some_and(|hooks| {
            hooks.handles_auto_compaction() || hooks.directories.awaiting_main_agent_compaction()
        })
    }

    fn before_auto_compaction<'a>(
        &'a mut self,
        interrupt: Option<&'a Interrupt>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + 'a>> {
        Box::pin(async move {
            let result = self
                .before_compaction(CompactTrigger::Auto, "", interrupt)
                .await;
            (result.blockers.is_empty() && !interrupt.is_some_and(Interrupt::requested))
                .then(|| result.instructions.join("\n\n"))
        })
    }

    fn after_auto_compaction_with_log<'a>(
        &'a mut self,
        summary: &'a str,
        interrupt: Option<&'a Interrupt>,
        journal: Option<&'a mut dyn MessageLog>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(self.after_compaction(CompactTrigger::Auto, summary, interrupt, journal))
    }

    fn prepare_system_prompt(
        &mut self,
        journal: Option<&mut dyn MessageLog>,
    ) -> Result<(), ModelError> {
        if let Some(hooks) = &self.compaction_hooks {
            hooks
                .directories
                .prepare_request_prompt(journal)
                .map_err(ModelError::Protocol)?;
        }
        Ok(())
    }

    fn checkpoint_tool_state(&self, name: &str, log: &mut dyn MessageLog) -> std::io::Result<()> {
        if name == "Skill"
            && let Some(mcp) = &self.mcp
        {
            log.record_mcp_skill_manifests(mcp.held_skills.snapshot())?;
        }
        Ok(())
    }
    fn take_model_context_with_log(&mut self, journal: Option<&dyn MessageLog>) -> ModelContext {
        self.collect_model_context(journal)
    }

    fn before_model_request_context_with_log<'a>(
        &'a mut self,
        after: usize,
        log: Option<&'a mut dyn MessageLog>,
    ) -> futures_util::future::BoxFuture<'a, io::Result<Vec<String>>> {
        self.collect_request_context(after, log)
    }

    fn git_status_snapshot<'a>(&'a mut self, cwd: &'a Path) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            crate::worktree::git_status_snapshot(cwd, self.git_snapshot_rules.as_deref()?).await
        })
    }

    fn running_background_task_context(&self) -> Option<String> {
        self.background.running_task_context()
    }

    fn drop_unavailable_deferred_tool(&self) -> bool {
        std::env::var_os("CLAUDE_CODE_DROP_UNAVAILABLE_DEFERRED_TOOL")
            .is_some_and(|value| value == "1")
    }

    fn skip_deferred_tool_resume(&self) -> bool {
        (self.final_only || self.structured_output.is_some()) && deferred_tool_resume_disabled()
    }

    fn on_deferred_tool_dropped(
        &mut self,
        call: &Block,
        cwd: &std::path::Path,
    ) -> std::io::Result<()> {
        if let Some(output) = &mut self.structured_output
            && let Some(tool) = crate::sdk_hooks::deferred_call_payload(call, cwd)
        {
            output.dropped_deferred_tool(tool)?;
        }
        Ok(())
    }

    fn before_stop_with_log<'a>(
        &'a mut self,
        check: StopCheck<'a>,
        interrupt: Option<&'a Interrupt>,
        journal: Option<&'a mut dyn MessageLog>,
    ) -> BoxFuture<'a, std::io::Result<HookFeedback>> {
        self.run_stop_hooks(check, interrupt, journal)
    }

    fn on_stop_failure<'a>(
        &'a mut self,
        failure: StopFailure<'a>,
        interrupt: Option<&'a Interrupt>,
    ) -> BoxFuture<'a, ()> {
        self.report_stop_failure(failure, interrupt)
    }

    fn tool_interceptor(&self) -> Option<&dyn ToolInterceptor> {
        self.tool_hooks
            .as_ref()
            .map(|hooks| hooks as &dyn ToolInterceptor)
    }

    fn on_tool_notice(&mut self, event: Value) {
        if let Some(output) = &mut self.structured_output {
            output.event(event);
        } else if let Some(content) = event["content"].as_str() {
            if let Some(transcript) = &self.transcript {
                transcript.notice("Notice", content, tui::transcript::Tone::Warning);
            }
            eprintln!("{}", tui::safe_text(content));
        }
    }

    fn on_goal_evaluation(&mut self, evaluation: &noa_code_agent::GoalEvaluation) {
        if let Some(transcript) = &self.transcript {
            transcript.goal_evaluation(evaluation);
        }
    }

    fn request_tools(&self) -> Vec<Box<dyn Tool>> {
        let mut tools = self.mcp_tools();
        tools.retain(|tool| noa_code_tools::skill_permits_tool(&tool.spec().name));
        if self.capture_fork_parent() {
            tools
                .into_iter()
                .map(|tool| Box::new(noa_code_agent::SharedTool::from(tool)) as Box<dyn Tool>)
                .collect()
        } else {
            tools
        }
    }

    fn project_request_messages<'a>(
        &self,
        messages: Cow<'a, [Message]>,
        tools: &[ToolSpec],
        catalog: Option<ToolSearchCatalog<'_>>,
    ) -> Cow<'a, [Message]> {
        crate::mcp::project_instructions(messages, tools, catalog, self.mcp.iter(), true)
    }

    fn capture_fork_parent(&self) -> bool {
        agent_profiles::FORK_FILES
            .try_with(Option::is_some)
            .unwrap_or(false)
    }

    fn set_fork_parent(&mut self, parent: Option<Arc<noa_code_agent::ForkParent>>) {
        let _ = agent_profiles::FORK_FILES.try_with(|files| {
            if let Some(files) = files {
                *files.parent.lock().expect("fork parent") = parent;
            }
        });
    }

    fn resolve_missing_tool<'a>(
        &self,
        name: &'a str,
        replaying: bool,
    ) -> Option<ToolResolution<'a>> {
        if !noa_code_tools::skill_permits_tool(name)
            || self
                .agent_tools
                .as_ref()
                .is_some_and(|selection| !selection.permits(name))
        {
            return None;
        }
        self.mcp_search
            .resolve_missing_tool(self.mcp.as_ref()?, name, replaying)
    }

    fn request_models(&self) -> Option<Arc<RequestModels>> {
        self.request_models
            .read()
            .expect("SDK model selection")
            .clone()
    }

    fn interrupt(&self) -> Option<Interrupt> {
        active_interrupt()
    }

    fn pause_at_model_request(&self) -> Option<Interrupt> {
        self.turn_pause.clone()
    }

    fn take_background_notifications(&mut self) -> Vec<String> {
        self.emit_background_events();
        let notifications = self.background.notifications();
        if let Some(transcript) = &self.transcript {
            transcript.background(&notifications);
        }
        notifications
    }

    fn before_background_notifications_recorded(
        &mut self,
        message: &Message,
        log: &dyn MessageLog,
    ) -> io::Result<()> {
        self.background.prepare_mcp_deliveries(message, log)
    }

    fn background_notifications_recorded(&mut self, message: &Message) {
        self.background.confirm_mcp_deliveries(message);
    }

    fn take_queued_input(&mut self, cwd: &Path) -> Option<QueuedInput> {
        let (text, selection) = if let Some(queue) = &self.worker_turn_queue {
            queue.take_message()?
        } else {
            let (queue, directories, ultrathink_enabled) = self.pending_inputs.as_ref()?;
            if directories.has_prompt_hooks() {
                return None;
            }
            let draft = queue.take_message(self.slash_commands, *ultrathink_enabled)?;
            (draft.text, draft.ide_selection)
        };
        let context = self
            .ide
            .as_ref()
            .and_then(|ide| ide.prompt_context(&selection, cwd));
        Some(QueuedInput {
            text,
            context: context.into_iter().collect(),
        })
    }

    fn on_queued_message(&mut self, message: &Message) {
        self.goal.user_prompt();
        self.prepare_async_hook_context(None);
        if let Some(effort) = self
            .queued_request_models
            .write()
            .expect("pending effort")
            .take()
        {
            effort.apply(&self.request_models);
        }
        let text = noa_code_agent::response_text(&message.blocks);
        if let Some((queue, _, _)) = &self.pending_inputs {
            queue.remember_sent(text.clone());
        }
        self.on_user_input(message);
        if self.worker_turn_queue.is_some()
            && let Some(output) = &mut self.structured_output
        {
            output.event(json!({
                "type":"user", "parent_tool_use_id":null, "isReplay":true,
                "message":{"role":"user","content":text},
            }));
        }
        if self.rich && !self.fullscreen() {
            self.notice("You", &text, Color::Blue);
        }
    }

    fn on_text(&mut self, text: &str) {
        self.record_text(text);
        self.render_text(text);
    }

    fn on_server_tool(&mut self, model: Option<&str>, block: &Value) {
        if self.final_only {
            return;
        }
        let Some(status) = tui::transcript::advisor_status(&mut self.advisor_call, model, block)
        else {
            return;
        };
        if let Some(transcript) = &self.transcript {
            transcript.advisor_activity(Some(&status));
        }
        if self.rich {
            self.notice(&status, "", Color::Cyan);
        } else {
            self.end_response();
            eprintln!("{status}");
        }
    }

    fn streams_display_batches(&self) -> bool {
        !self.final_only && self.display_turn.is_some() && self.display_hooks().is_some()
    }

    fn on_stream_text<'a>(&'a mut self, text: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.record_text(text);
            let Some(turn) = &mut self.display_turn else {
                self.render_text(text);
                return;
            };
            let Some(mut message) = turn.message.take().or_else(|| DisplayMessage::new().ok())
            else {
                self.render_text(text);
                return;
            };
            message.pending.push_str(text);
            if let Some(lines) = message.complete_lines() {
                let display = self
                    .display_batch(&mut message, &lines, false, self.interrupt().as_ref())
                    .await;
                self.render_text(if self.verbose_display {
                    &lines
                } else {
                    display.as_deref().unwrap_or(&lines)
                });
            }
            if let Some(turn) = &mut self.display_turn {
                turn.message = Some(message);
            }
        })
    }

    fn on_tool_call(&mut self, name: &str, input: &Value) {
        self.show_tool_call(name, input);
    }

    fn on_tool_result(&mut self, name: &str, output: &ToolOutput) {
        self.show_tool_result(name, output);
    }

    fn on_tool_result_with_id(&mut self, id: &str, name: &str, output: &ToolOutput) {
        self.record_tool_result(id, name, output);
    }

    fn on_retry(&mut self, error: &ModelError, delay: Duration, attempt: u32, attempts: u32) {
        self.show_retry(error, delay, attempt, attempts);
    }

    fn on_cache_read(&mut self, tokens: u64) {
        if self.usage {
            return;
        }
        if !self.rich {
            eprintln!("\ncache read: {tokens} input tokens");
        }
    }

    fn on_usage(&mut self, usage: &TokenUsage) {
        self.observe_usage(usage);
    }

    fn on_model_request(&mut self) {
        if let Some(diagnostics) = &self.model_diagnostics {
            diagnostics.log(crate::model_diagnostics::LogLevel::Debug, "api", || {
                "Model request started".into()
            });
        }
        if let Some(turn) = &mut self.display_turn {
            turn.message = None;
            turn.report = None;
            turn.failure = None;
        }
        self.model_cache.touch();
        if let Some(transcript) = &self.transcript {
            transcript.reset_partial();
        }
        if let Some(output) = &mut self.structured_output {
            output.request();
        }
    }

    fn on_primary_model(&mut self, model: &str) {
        self.model_cache.record(model);
        self.file_read_state
            .set_implicit_reads(crate::sdk_file::allows_implicit_read(model));
        if let Some(output) = &mut self.structured_output {
            output.set_model(model);
        }
    }

    fn on_model_attempt(&mut self, duration: Duration) {
        self.model_cache.touch();
        if let Some(output) = &mut self.structured_output {
            output.attempt(duration);
        }
    }

    fn switch_on_refusal(&mut self, from: &str, to: &str) -> bool {
        let switch = match self.switch_models_on_flag {
            Some(false) if self.final_only || !tui::available() => false,
            Some(false) => self.ask_refusal_switch(to),
            _ => true,
        };
        if switch {
            self.refusal_model = Some(to.to_owned());
            self.switch_model(
                from,
                to,
                &format!("A safety classifier flagged this request on {from}. Switched to {to}."),
            );
        }
        switch
    }

    fn on_model_fallback(&mut self, from: &str, to: &str) {
        let detail = format!("Model {from} unavailable. Trying {to} for this turn.");
        self.switch_model(from, to, &detail);
    }

    fn on_model_access_fallback(&mut self, from: &str, to: &str) {
        self.switch_model(from, to, &crate::model_access::notice(to, from));
    }

    fn on_user_input(&mut self, message: &Message) {
        self.note_user_input(message);
    }

    fn on_request_context(
        &mut self,
        request: &Request<'_>,
        summary_indices: &[usize],
        can_compact: bool,
        tool_result_contexts: &[noa_code_agent::ToolResultContext<'_>],
    ) {
        if let Some(hooks) = &self.tool_hooks {
            hooks.note_model_request(request, summary_indices, can_compact, tool_result_contexts);
        }
        self.file_read_state
            .set_read_tool_available(request.tools.iter().any(|tool| tool.name == "read"));
        if let Some(model) = &self.idle_model {
            self.idle_request = Some(IdleRequest {
                model: model.clone(),
                system: request.system.to_owned(),
                tools: request.tools.to_vec(),
                catalog: None,
                messages: request.messages.to_vec(),
                started_at: Instant::now(),
                started_wall: SystemTime::now(),
                tokens: None,
                finished: false,
            });
        }
        if let Some(context) = &self.live_context {
            context.write().expect("live context").request(request);
        }
    }

    fn on_request_context_with_tool_search(
        &mut self,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
        summary_indices: &[usize],
        can_compact: bool,
        tool_result_contexts: &[noa_code_agent::ToolResultContext<'_>],
    ) {
        self.on_request_context(request, summary_indices, can_compact, tool_result_contexts);
        if let Some(snapshot) = &mut self.idle_request {
            snapshot.catalog = catalog
                .map(|catalog| (catalog.search_name.to_owned(), catalog.definitions.to_vec()));
        }
    }

    fn prepare_prompt_suggestion(
        &mut self,
        (model, client): (&str, &dyn ModelClient),
        request: &Request<'_>,
        catalog: Option<noa_code_core::ToolSearchCatalog<'_>>,
        reply: &[Block],
    ) {
        self.prompt_prediction = None;
        if self.suggest_prompt
            && request.messages.len() > 1
            && self.latest_usage.as_ref().is_some_and(|usage| {
                usage.cache_read_input_tokens.unwrap_or_default() > 0
                    || usage.cache_write_input_tokens.unwrap_or_default() > 0
            })
            && let Some(client) = client.for_prompt_suggestion()
        {
            self.prompt_prediction = Some(Box::new(crate::prompt_suggestions::Prediction::new(
                client, model, request, catalog, reply,
            )));
        }
    }

    fn on_message(&mut self, message: &Message, stop: Option<&StopReason>) {
        self.record_message(message, stop, None);
    }

    fn on_assistant_message<'a>(
        &'a mut self,
        message: &'a Message,
        stop: &'a StopReason,
        interrupt: Option<&'a Interrupt>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(status) = &self.working_status {
                status.assistant(noa_code_agent::has_compaction_summary(message));
            }
            let display = self.display_assistant(message, interrupt).await;
            self.response_line.finish_reply();
            if self.advisor_call.is_none() {
                self.clear_advisor_activity();
            }
            self.record_message(message, Some(stop), display.as_deref());
        })
    }

    fn record_request_usage(&mut self, usage: &RecordedUsage) -> std::io::Result<()> {
        self.goal.record_tokens(&usage.tokens);
        let spent = self.background.spend().total_usd();
        self.background.record_usage(usage);
        if self.cost_warnings
            && self.rich
            && let Some(warning) =
                crate::usage_view::cost_warning(spent, self.background.spend().total_usd())
        {
            self.announce("Cost", &warning, tui::transcript::Tone::Warning);
        }
        if let Some(status) = &self.working_status {
            status.request(usage);
        }
        if self
            .idle_request
            .as_ref()
            .is_some_and(|request| Some(request.model.name.as_str()) != usage.model.as_deref())
        {
            self.idle_request = None;
        }
        if let Some(transcript) = &self.transcript {
            transcript.metered_reply(usage);
        }
        Ok(())
    }

    fn request_extensions(
        &self,
        request: &Request<'_>,
        servers: &std::collections::BTreeSet<String>,
    ) -> Option<noa_code_agent::RequestExtensions> {
        Some(usage_extensions(
            request,
            servers,
            self.usage_skills.as_deref(),
            self.mcp.as_ref(),
            (None, &[]),
        ))
    }

    fn budget_exhausted(&self) -> bool {
        self.background.spend().exhausted()
    }

    fn on_auto_compaction(&mut self, pre_tokens: Option<u64>) {
        if let Some(output) = &mut self.structured_output {
            output.compact_boundary("auto", pre_tokens);
        }
        if self.rich {
            self.announce(
                "Context",
                "Conversation compacted automatically",
                tui::transcript::Tone::Info,
            );
        } else if !self.final_only {
            eprintln!("\nConversation compacted automatically.");
        }
    }

    fn on_final_answer(&mut self, answer: Value) {
        self.structured_answer = Some(answer);
    }
}
