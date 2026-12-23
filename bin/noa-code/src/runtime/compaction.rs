use super::*;

pub enum Compaction {
    Empty,
    Interrupted,
    Blocked(String),
    Summary(String),
}

impl Terminal {
    pub(crate) async fn after_compaction(
        &mut self,
        trigger: CompactTrigger,
        summary: &str,
        interrupt: Option<&Interrupt>,
        journal: Option<&mut dyn MessageLog>,
    ) {
        if let Some(advisor) = &self.advisor_availability {
            advisor.reset_pairing();
        }
        let Some(hooks) = &self.compaction_hooks else {
            if let Some(files) = &self.usage_skills {
                files.reload_skills();
            }
            return;
        };
        let sdk = hooks.sdk.as_ref().map(|sdk| (&sdk.hooks, &sdk.host));
        let has_hooks = sdk.is_some()
            || hooks.directories.awaiting_main_agent_compaction()
            || hooks.directories.has_compaction_hooks()
            || hooks.directories.has_start_hooks(StartSource::Compact);
        hooks.directories.promote_main_agent_prefix();
        let feedback = if has_hooks {
            hooks
                .run(CompactEvent::After, trigger, summary, interrupt)
                .await;
            crate::sdk_hooks::start_session(
                &hooks.directories,
                &hooks.cwd,
                hooks.input.clone(),
                StartSource::Compact,
                sdk,
                interrupt,
            )
            .await
        } else {
            crate::sdk_hooks::StartFeedback::default()
        };
        let directories = hooks.directories.clone();
        let files = hooks.files.clone();
        self.apply_session_start_context(feedback.context, feedback.notices, true, &files);
        self.reload_compacted_instructions(&directories, &files, journal);
    }

    pub(crate) fn reload_compacted_instructions(
        &mut self,
        directories: &crate::settings::DirectorySettings,
        files: &noa_code_tools::ContextFiles,
        journal: Option<&mut dyn MessageLog>,
    ) {
        if let Err(error) = directories
            .reload_compacted_instructions(&files.explicit_workspace_directories(), journal)
        {
            self.on_tool_notice(serde_json::json!({
                "type":"system", "subtype":"informational", "level":"warning",
                "content":format!("Cannot reload instructions after compaction: {error}"),
            }));
        }
    }

    pub(super) async fn before_compaction(
        &mut self,
        trigger: CompactTrigger,
        focus: &str,
        interrupt: Option<&Interrupt>,
    ) -> CompactFeedback {
        let Some(hooks) = &self.compaction_hooks else {
            return CompactFeedback::default();
        };
        let mut result = hooks
            .run(CompactEvent::Before, trigger, focus, interrupt)
            .await;
        for notice in result.notices.drain(..) {
            if let Some(output) = &mut self.structured_output {
                output.event(notice);
            } else if let Some(content) = notice["content"].as_str() {
                eprintln!("{}", tui::safe_text(content));
            }
        }
        result
    }
}

impl Runtime {
    pub(crate) async fn compact_while_idle(
        &self,
        request: IdleRequest,
        journal: &mut SessionJournal,
        terminal: &mut Terminal,
    ) -> Result<Compaction, ModelError> {
        let interrupt = terminal.interrupt();
        let feedback = terminal
            .before_compaction(CompactTrigger::Auto, "", interrupt.as_ref())
            .await;
        if interrupt.as_ref().is_some_and(Interrupt::requested) {
            return Ok(Compaction::Interrupted);
        }
        if !feedback.blockers.is_empty()
            || !request.cache_is_warm(Instant::now(), SystemTime::now())
        {
            return Ok(Compaction::Empty);
        }
        terminal.stage("Compacting idle conversation");
        let latest_usage = terminal.latest_usage.clone();
        let mut usage = None;
        let focus = feedback.instructions.join("\n\n");
        let catalog = request.catalog.as_ref().map(|(search_name, definitions)| {
            noa_code_core::ToolSearchCatalog {
                search_name,
                definitions,
            }
        });
        let work = self.agent.summarize_cached_context_with_tool_search(
            Request {
                system: &request.system,
                tools: &request.tools,
                messages: &request.messages,
            },
            catalog,
            &focus,
            terminal,
            &mut usage,
        );
        let result = match interrupt {
            Some(token) => token.until(work).await,
            None => Some(work.await),
        };
        terminal.latest_usage = latest_usage;
        terminal.save_advisor_pairing(journal)?;
        if let Some(usage) = usage {
            journal.record_request_usage(usage).map_err(|error| {
                ModelError::Protocol(format!("cannot save idle compaction usage: {error}"))
            })?;
        }
        match result {
            Some(summary) => summary.map(Compaction::Summary),
            None => Ok(Compaction::Interrupted),
        }
    }

    pub async fn compact_conversation(
        &self,
        history: &History,
        journal: &mut SessionJournal,
        focus: &str,
        terminal: &mut Terminal,
    ) -> Result<Compaction, ModelError> {
        if history.0.is_empty()
            || journal
                .compaction()
                .is_some_and(|compaction| compaction.message_count() == history.0.len())
        {
            return Ok(Compaction::Empty);
        }
        let mut combined = Cow::Borrowed(focus);
        if history.1 != Some(StopReason::ToolUse) && terminal.compaction_hooks.is_some() {
            let interrupt = terminal.interrupt();
            let result = terminal
                .before_compaction(CompactTrigger::Manual, focus, interrupt.as_ref())
                .await;
            if interrupt.as_ref().is_some_and(Interrupt::requested) {
                return Ok(Compaction::Interrupted);
            }
            if !result.blockers.is_empty() {
                let detail = tui::safe_text(&result.blockers.join("\n"));
                return Ok(Compaction::Blocked(format!(
                    "Compaction blocked by PreCompact hook: {detail}"
                )));
            }
            if !result.instructions.is_empty() {
                combined = Cow::Owned(
                    std::iter::once(focus)
                        .chain(result.instructions.iter().map(String::as_str))
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n\n"),
                );
            }
        }
        self.summarize_conversation(history, journal, 0..history.0.len(), &combined, terminal)
            .await
    }

    pub async fn summarize_conversation(
        &self,
        history: &History,
        journal: &mut SessionJournal,
        mut range: Range<usize>,
        focus: &str,
        terminal: &mut Terminal,
    ) -> Result<Compaction, ModelError> {
        let (messages, stop) = history;
        if range.is_empty() {
            return Ok(Compaction::Empty);
        }
        if *stop == Some(StopReason::ToolUse) {
            return Err(ModelError::Protocol(
                "finish the pending tool calls before compacting".into(),
            ));
        }
        let mut previous = journal.compaction();
        let mut previous_summary = "";
        if let Some((after, summary)) = previous.and_then(|compaction| compaction.prefix())
            && range.start == 0
            && after <= range.end
        {
            previous_summary = summary;
            range.start = after;
            previous = None;
        }
        let messages = match previous {
            Some(compaction) => compaction.project_range(messages, range, None),
            None => Cow::Borrowed(&messages[range]),
        };
        let tasks = crate::sessions::user_tasks(&messages, &[]);
        let earlier = tasks[tasks.len().saturating_sub(20)..]
            .iter()
            .map(|task| &task[..task.floor_char_boundary(1_200)])
            .collect::<Vec<_>>()
            .join("\n\n");
        terminal.stage("Compacting conversation");
        let latest_usage = terminal.latest_usage.clone();
        let interrupt = terminal.interrupt();
        let mut usage = None;
        let work = self.agent.summarize_context_metered(
            previous_summary,
            &earlier,
            &messages,
            focus,
            terminal,
            &mut usage,
        );
        let result = match interrupt {
            Some(token) => match token.until(work).await {
                Some(summary) => summary.map(Compaction::Summary),
                None => Ok(Compaction::Interrupted),
            },
            None => work.await.map(Compaction::Summary),
        };
        terminal.latest_usage = latest_usage;
        terminal.save_advisor_pairing(journal)?;
        if let Some(usage) = usage {
            terminal.record_request_usage(&usage).map_err(|error| {
                ModelError::Protocol(format!("cannot record compaction usage: {error}"))
            })?;
            journal.record_request_usage(usage).map_err(|error| {
                ModelError::Protocol(format!("cannot save compaction usage: {error}"))
            })?;
        }
        result
    }
}
