use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::Path;

use noa_code_agent::{MessageLog, is_conversation_ended};
use noa_code_core::StopReason;
use noa_code_noa::TerminalTab;
use noa_code_tools::Approval;

use crate::approval_dialog::approve_action_tui;
use crate::conversation::{Conversation, ForkSource};
use crate::prompt_turn::ForegroundDestination;
use crate::providers::Backend;
use crate::runtime::Terminal;
use crate::session_resume::{attach_command, choose_resume_session, resume_saved_session};
use crate::{
    agent_profiles, background_sessions, background_tasks, ide, sessions, side_questions, tui,
    worktree,
};

pub(crate) fn show_tasks(tasks: &background_tasks::Tasks, command: background_tasks::Command<'_>) {
    let report = tasks.command(command);
    if !report.is_empty() {
        println!("{}", tui::safe_text(&report));
    }
}

pub(crate) fn background_prompt(text: &str) -> Option<(bool, &str)> {
    let (command, prompt) = tui::split_command(text);
    match command {
        "/bg" | "/background" => Some((false, prompt)),
        "/fork" => Some((true, prompt)),
        _ => None,
    }
}

pub(crate) async fn transfer_background(
    conversation: &mut Conversation<'_, '_>,
    resume_options: &[OsString],
    copy: bool,
    prompt: &str,
    rich: bool,
) -> bool {
    let operation = if copy { "fork" } else { "background" };
    if conversation.runtime.code_mode.is_active() {
        eprintln!(
            "Cannot {operation} this session: Code Mode sessions cannot run in the background or start a background fork."
        );
        return false;
    }
    match conversation
        .background_session(resume_options, copy, prompt, false, rich, &[])
        .await
    {
        Ok(Some(id)) => {
            if copy {
                let state = if prompt.is_empty() {
                    "awaiting prompt"
                } else {
                    "running"
                };
                println!("Forked background session {} ({state})", &id[..8]);
            } else {
                println!("Background session {}", &id[..8]);
            }
            !copy
        }
        Ok(None) => false,
        Err(error) => {
            eprintln!("Cannot {operation} this session: {error}");
            false
        }
    }
}

pub(crate) fn idle_background(
    terminal: &mut Terminal,
    state: &mut sessions::ConversationState,
    approve: Approval,
) -> io::Result<bool> {
    TerminalTab::set_background_progress(terminal.background.has_running_agents());
    if !terminal.live_background || state.history.1.as_ref().is_some_and(is_conversation_ended) {
        return Ok(false);
    }
    terminal
        .background
        .service_approvals(approve, io::stderr().is_terminal());
    record_background_context(terminal, state)?;
    Ok(terminal.background.can_wake(state.history.1.as_ref()))
}

pub(crate) fn record_background_context(
    terminal: &mut Terminal,
    state: &mut sessions::ConversationState,
) -> io::Result<()> {
    terminal.emit_background_events();
    if state.history.1 != Some(StopReason::ToolUse)
        && !state
            .history
            .1
            .as_ref()
            .is_some_and(noa_code_agent::is_deferred)
    {
        for text in terminal.background.take_context_only() {
            let message = noa_code_core::Message {
                role: noa_code_core::Role::User,
                blocks: vec![noa_code_core::Block::ModelContext(text)],
            };
            state.journal.append(&message, state.history.1.as_ref())?;
            state.history.0.push(message);
        }
    }
    Ok(())
}

impl Conversation<'_, '_> {
    pub(crate) async fn show_tasks(
        &mut self,
        command: background_tasks::Command<'_>,
        terminal: &Terminal,
    ) -> io::Result<()> {
        if matches!(command, background_tasks::Command::List) {
            let tasks = self.background.subagent_tasks();
            let mcp = self.background.mcp_tasks();
            let saved = if self.model_controls.settings.subagent_history_enabled()
                && self.state.journal.path().is_some()
            {
                self.subagent_followups
                    .set_storage(&self.state.journal)
                    .and_then(|()| self.subagent_followups.saved_subagent_tasks())
                    .unwrap_or_else(|error| {
                        eprintln!(
                            "Cannot list saved subagents: {}",
                            tui::safe_text(&error.to_string())
                        );
                        Vec::new()
                    })
            } else {
                Vec::new()
            };
            let saved: Vec<_> = saved
                .into_iter()
                .filter(|saved| !tasks.iter().any(|task| task.id == saved.id))
                .collect();
            if !tasks.is_empty() || !saved.is_empty() || !mcp.is_empty() {
                let side = terminal.slash_commands.then_some(tui::SubagentQuestions {
                    agent: &self.runtime.agent,
                    threads: self.side_thread,
                    can_fork: self.runtime.forks.enabled(),
                });
                match tui::with_async_dialog(tui::choose_background_task(
                    &tasks,
                    &saved,
                    &mcp,
                    side,
                    terminal.response_line.max_prose_width(),
                    &self.model_controls.settings.time_format_preference().0,
                ))
                .await?
                {
                    None => return Ok(()),
                    Some(tui::BackgroundTaskChoice::Summary) => {}
                    Some(tui::BackgroundTaskChoice::ForkSideQuestion(exchange)) => {
                        if let Err(error) =
                            self.launch_fork_task("", terminal, approve_action_tui, Some(exchange))
                        {
                            eprintln!(
                                "Cannot start conversation fork: {}",
                                tui::safe_text(&error.to_string())
                            );
                        }
                        return Ok(());
                    }
                    Some(tui::BackgroundTaskChoice::Stop(id)) => {
                        println!(
                            "{}",
                            tui::safe_text(&self.background.stop_or_dismiss_subagent(&id))
                        );
                        return Ok(());
                    }
                    Some(tui::BackgroundTaskChoice::StopMcp(id)) => {
                        show_tasks(self.background, background_tasks::Command::Stop(&id));
                        return Ok(());
                    }
                    Some(tui::BackgroundTaskChoice::ReopenMcp(id)) => {
                        show_tasks(self.background, background_tasks::Command::Answer(&id));
                        return Ok(());
                    }
                    Some(tui::BackgroundTaskChoice::FollowUp { id, text }) => {
                        let queued = if let Some(job) = self.background.running_subagent(&id) {
                            job.deliver_subagent_prompt(&text).await
                        } else {
                            None
                        };
                        let output = queued.unwrap_or_else(|| match &self.runtime.skill_runner {
                            Some(runner) => {
                                runner.follow_subagent(self.subagent_followups, &id, &text, || {
                                    self.fork_from_parent(
                                        terminal,
                                        approve_action_tui,
                                        Some(runner.fork_policy()),
                                    )
                                })
                            }
                            None => {
                                noa_code_core::ToolOutput::error("This subagent is unavailable.")
                            }
                        });
                        println!("{}", tui::safe_text(&output.content));
                        return Ok(());
                    }
                }
            }
        }
        show_tasks(self.background, command);
        Ok(())
    }

    pub(crate) fn launch_fork(
        &mut self,
        command: Result<&str, &'static str>,
        terminal: &Terminal,
        approve: Approval,
    ) -> io::Result<()> {
        let prompt = match command {
            Ok(prompt) => prompt,
            Err(notice) => {
                println!("{notice}");
                return Ok(());
            }
        };
        self.launch_fork_task(prompt, terminal, approve, None)
    }

    pub(crate) fn launch_fork_task(
        &mut self,
        prompt: &str,
        terminal: &Terminal,
        approve: Approval,
        exchange: Option<side_questions::Exchange>,
    ) -> io::Result<()> {
        if prompt.is_empty() && exchange.is_none() {
            println!("Enter a task for the conversation fork.");
            return Ok(());
        }
        if !self.runtime.forks.enabled() {
            println!("Conversation forks require background tasks.");
            return Ok(());
        }
        let policy = self
            .runtime
            .skill_runner
            .as_ref()
            .map(agent_profiles::SkillRunner::fork_policy);
        if policy.is_some() {
            if *self.save_next && !self.state.journal.is_saved() {
                self.save_initial_managed()?;
            }
            if let Some(path) = self.state.journal.path() {
                self.directories.set_transcript(path.to_owned());
                self.subagent_followups.set_storage(&self.state.journal)?;
            }
        }
        let mut fork = self.fork_from_parent(terminal, approve, policy)?;
        let from_side_question = exchange.is_some();
        let prompt = match exchange {
            Some(exchange) => {
                let (history, prompt) =
                    side_questions::fork_seed(std::mem::take(&mut fork.history.0), exchange);
                fork.history = history;
                prompt
            }
            None => prompt.to_owned(),
        };
        let output =
            self.runtime
                .forks
                .launch(fork, prompt, self.background, self.subagent_followups)?;
        if !from_side_question && !output.is_error && self.state.history.0.is_empty() {
            let notice = noa_code_core::Message {
                role: noa_code_core::Role::User,
                blocks: vec![noa_code_core::Block::ModelContext(
                    "The user started a background conversation fork.".into(),
                )],
            };
            let stop = StopReason::EndTurn;
            self.state.journal.append(&notice, Some(&stop))?;
            self.state.history = (vec![notice], Some(stop));
        }
        println!("{}", tui::safe_text(&output.content));
        Ok(())
    }

    fn fork_from_parent(
        &self,
        terminal: &Terminal,
        approve: Approval,
        policy: Option<u64>,
    ) -> io::Result<agent_profiles::ConversationFork> {
        ForkSource {
            runtime: self.runtime,
            config: self.config,
            model_controls: self.model_controls,
            provider: self.provider,
            api: self.api,
            mcp: self.mcp,
            directories: self.directories,
            background: self.background,
            rules: self.permission_rules,
            transcript: self.state.journal.path().map(Path::to_owned),
            read_state: terminal.file_read_state.clone(),
            usage: self.state.journal.usage_recorder(),
            auto_compaction: self.config_controls.auto_compaction_enabled(),
        }
        .build(
            self.state.history.clone(),
            self.state.journal.compaction().cloned(),
            terminal.mcp_tools(),
            approve,
            policy,
        )
    }

    pub(crate) async fn background_for_agents(
        &mut self,
        resume_options: &[OsString],
        composer: &tui::Composer,
        rich: bool,
    ) -> Option<String> {
        let Some(queued_prompts) = composer.queued_background_prompts() else {
            eprintln!("{}", tui::CANNOT_OPEN_AGENTS_WITH_QUEUED_INPUT);
            return None;
        };
        match self
            .background_session(resume_options, false, "", true, rich, &queued_prompts)
            .await
        {
            Ok(id) => id,
            Err(error) => {
                eprintln!("Cannot open agents: {error}");
                None
            }
        }
    }

    pub(crate) async fn resume(
        &mut self,
        choice: Option<&Path>,
        options: &[OsString],
        composer: Option<&tui::Composer>,
        rich: bool,
    ) -> Option<ForegroundDestination> {
        let result = async {
            let path = choose_resume_session(
                &self.config.cwd,
                choice,
                rich,
                Some((&self.state.journal, self.mcp.peers.as_deref())),
            )?;
            let Some(path) = path else {
                return Ok(None);
            };
            let target = background_sessions::running_conversation(&path)?;
            if let Some(target) = target {
                let can_transfer = (self.automatic_storage || self.state.journal.is_saved())
                    && self.model_controls.settings.agent_view_enabled()
                    && io::stdin().is_terminal()
                    && io::stderr().is_terminal();
                let queued_prompts = match composer {
                    Some(composer) => composer.queued_background_prompts(),
                    None => Some(Vec::new()),
                };
                if let Some(queued_prompts) = queued_prompts.filter(|_| can_transfer)
                    && let Some(attachment) =
                        background_sessions::PreparedAttachment::prepare(&target)?
                    && self
                        .background_session(options, false, "", true, rich, &queued_prompts)
                        .await?
                        .is_some()
                {
                    return Ok(Some(ForegroundDestination::Attach(attachment)));
                }
                return Err(attach_command(&target));
            }
            resume_saved_session(
                &path,
                options,
                self.context_files,
                (&self.config.cwd, self.directories),
                (self.background, self.state),
                (
                    Some(&self.effective_model()),
                    self.runtime.permissions.name(),
                ),
            )
            .await?;
            Ok(None)
        }
        .await;
        match result {
            Ok(destination) => destination,
            Err(error) => {
                let message = format!("Cannot open session: {error}");
                tui::eprint_wrapped(&message);
                None
            }
        }
    }

    async fn background_session(
        &mut self,
        resume_options: &[OsString],
        copy: bool,
        prompt: &str,
        allow_empty: bool,
        rich: bool,
        queued_prompts: &[ide::CarriedPrompt],
    ) -> io::Result<Option<String>> {
        if self.state.history.0.is_empty() && prompt.is_empty() && !allow_empty {
            return Err(io::Error::other(
                "Send a prompt before backgrounding the session.",
            ));
        }
        let approved_stops = if copy {
            BTreeMap::new()
        } else {
            let Some(stops) = self
                .background
                .approve_handoff(|stops| tui::confirm_background(stops, rich))?
            else {
                return Ok(None);
            };
            stops
        };
        self.runtime
            .permissions
            .record(self.config, &mut self.state.journal)?;
        if !self.state.journal.is_saved() {
            self.save_initial_managed()?;
        }
        self.state.journal.checkpoint_session_time()?;
        let path = self.state.journal.path().expect("saved foreground session");
        let identity = self
            .state
            .journal
            .storage_identity()?
            .expect("saved foreground transcript identity");
        let mut options = Vec::new();
        let mut arguments = resume_options.iter();
        while let Some(argument) = arguments.next() {
            if argument == "--permission-mode" || argument == "--permissions" {
                arguments.next();
            } else {
                options.push(argument.clone());
            }
        }
        let repo = copy
            .then(|| worktree::Repository::open(&self.config.cwd).ok())
            .flatten();
        let binding = self
            .state
            .journal
            .context()
            .worktree
            .as_ref()
            .filter(|_| copy);
        let origin = binding
            .map(|worktree| worktree.origin.as_path())
            .or_else(|| {
                repo.as_ref()
                    .and_then(|repo| repo.main_checkout().filter(|main| *main != repo.checkout))
            });
        let source_checkout = origin.map(|_| {
            binding
                .map(|worktree| worktree.root.as_path())
                .or_else(|| repo.as_ref().map(|repo| repo.checkout.as_path()))
                .expect("fork workspace")
        });
        for path in self
            .runtime
            .agent
            .additional_directories
            .iter()
            .filter(|path| {
                source_checkout
                    .is_none_or(|root| !path.starts_with(root) && !root.starts_with(path))
            })
        {
            let mut argument = OsString::from("--add-dir=");
            argument.push(path);
            options.push(argument);
        }
        let id = if copy {
            background_sessions::copy_foreground(
                origin.unwrap_or(&self.config.cwd),
                self.state.journal.name().as_deref(),
                (path, &identity),
                &options,
                prompt,
            )
        } else {
            let work = self.background.offer_handoff(&approved_stops)?;
            if !tokio::time::timeout(std::time::Duration::from_secs(10), work.ready())
                .await
                .map_err(|_| {
                    io::Error::other("A running subagent has not reached a model checkpoint.")
                })?
            {
                return Err(io::Error::other(
                    "The running subagents changed. Try again.",
                ));
            }
            let id = background_sessions::handoff(
                &self.config.cwd,
                self.state.journal.name().as_deref(),
                (path, &identity),
                &options,
                prompt,
                background_sessions::CarriedWork {
                    tasks: &work,
                    prompts: queued_prompts,
                    plugins: (self.plugin_reload.roots, self.plugin_reload.archives),
                    fast_mode: self.model_controls.fast_mode_handoff(),
                    extra_body: (self.provider == Backend::Anthropic)
                        .then(|| self.api.request_extra_body()),
                },
            )?;
            self.background.release_handoff(work);
            Ok(id)
        }?;
        Ok(Some(id))
    }
}
