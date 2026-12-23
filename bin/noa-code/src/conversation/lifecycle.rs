use std::io;
use std::path::Path;
use std::sync::Arc;

use noa_code_agent::{SessionResume, system_prompt};

use crate::conversation::{Conversation, PreviousConversation};
use crate::runtime::Terminal;
use crate::sdk_hooks::EndReason;
use crate::session_start::check_relocated_system_contexts;
use crate::session_status::session_model_status;
use crate::startup_input::{apply_session_start_feedback, session_start_input};
use crate::{managed_sessions, runtime, sdk_hooks, sessions, tui, worktree};

impl Conversation<'_, '_> {
    pub(crate) fn switch_hook_session(&self, path: Option<&Path>, id: Option<&str>, managed: bool) {
        if let Err(error) = self
            .directories
            .start_session(path, id, managed, false)
            .and_then(|()| {
                self.directories
                    .bind_workspace_directory_history(&self.state.journal)
            })
        {
            eprintln!("Cannot prepare directory hooks for this conversation: {error}");
            self.background.close_team();
        } else if let Err(error) = self
            .background
            .rebind_team(|| self.directories.ensure_hook_session())
        {
            eprintln!("Cannot prepare the agent team for this conversation: {error}");
        }
        self.runtime.permissions.clear_auto_denials();
        self.runtime.permissions.reset_removal_timeouts();
    }

    async fn start_hooks(&mut self, source: sdk_hooks::StartSource, terminal: &mut Terminal) {
        if !self.directories.needs_session_start(source) {
            if let Some(monitors) = &self.plugin_reload.monitors {
                Box::pin(monitors.new_session()).await;
            }
            return;
        }
        let mut input = session_start_input(
            &self.directories.session_id().expect("hook session ID"),
            &self.config.cwd,
            &self.state.journal,
            &self.runtime.permissions,
            self.config,
        );
        if self.state.journal.path().is_none() {
            input["transcript_path"] =
                self.directories.start_input(&self.config.cwd)["transcript_path"].clone();
        }
        let feedback = sdk_hooks::start_session(
            self.directories,
            &self.config.cwd,
            input,
            source,
            None,
            None,
        )
        .await;
        apply_session_start_feedback(
            feedback,
            terminal,
            &mut self.state.journal,
            self.context_files,
        );
        if let Some(monitors) = &self.plugin_reload.monitors {
            Box::pin(monitors.new_session()).await;
        }
    }

    pub(crate) async fn clear(&mut self, name: &str, terminal: &mut Terminal) -> bool {
        let prompt = match self
            .directories
            .prepare_conversation_prompt(&self.context_files.explicit_workspace_directories())
        {
            Ok(prompt) => prompt,
            Err(error) => {
                eprintln!(
                    "Cannot start a new conversation: {}",
                    tui::safe_text(&error)
                );
                return false;
            }
        };
        match self.state.clear(self.config, name, true, prompt.is_some()) {
            Ok(Some(path)) => {
                self.directories.set_transcript(path.clone());
                *self.previous = Some(PreviousConversation {
                    web_search_limit: terminal.web_search_limit.clone(),
                    path,
                    model: self.config.model.clone(),
                    effort: self.config.effort.clone(),
                    effort_override: self.model_controls.session_effort.borrow().clone(),
                    permission_mode: self.runtime.permissions.active_mode(),
                    hook_session_id: self
                        .background
                        .team_session_id()
                        .or_else(|| self.directories.session_id()),
                });
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("Cannot start a new conversation: {error}");
                return false;
            }
        }
        self.background.reset_conversation().await;
        self.mcp.held_skills.clear();
        self.directories
            .end_session(&self.config.cwd, EndReason::Clear)
            .await;
        *self.handoff = None;
        *self.findings = None;
        *self.save_next = self.automatic_storage;
        if let Err(error) = self.runtime.permissions.reset_plan(None) {
            eprintln!("Cannot reset the plan draft: {error}");
        }
        self.side_thread.clear();
        self.subagent_followups.clear();
        self.switch_hook_session(None, None, self.automatic_storage);
        if let Some(limits) = &self.api.rate_limits {
            limits.reset();
        }
        terminal.clear_web_search_limit();
        terminal.reset_conversation();
        if let Some(prompt) = prompt {
            self.config.system = system_prompt(&self.config.cwd);
            self.directories.promote_main_agent_prefix();
            self.directories.apply_conversation_prompt(prompt, false);
        }
        self.start_hooks(sdk_hooks::StartSource::Clear, terminal)
            .await;
        println!("Started a new conversation.");
        true
    }

    pub(crate) async fn resume_previous(
        &mut self,
        composer: Option<&mut tui::Composer>,
        terminal: &mut Terminal,
    ) -> io::Result<()> {
        let Some(previous) = self.previous.as_ref() else {
            println!("No previous session to resume.");
            return Ok(());
        };
        let from_model = self.effective_model();
        let resume = SessionResume::open(&previous.path)?;
        let saved = resume.snapshot();
        if saved.config.cwd != self.config.cwd
            || saved.config.provider != self.config.provider
            || saved.config.agent != self.config.agent
        {
            return Err(io::Error::other(
                "the previous session belongs to a different workspace or agent",
            ));
        }
        if let Some(worktree) = &saved.context.worktree {
            worktree::hooks::verify_binding(worktree)?;
        }
        let saved_dynamic_context = self
            .directories
            .instructions()
            .map(|instructions| check_relocated_system_contexts(&saved.messages, instructions))
            .transpose()
            .map_err(io::Error::other)?
            .unwrap_or(false);
        let prompt = (saved.context.system_prompt_unrecorded
            || self.directories.rebuilds_system_prompt())
        .then(|| {
            self.directories
                .prepare_conversation_prompt(&self.context_files.explicit_workspace_directories())
        })
        .transpose()
        .map_err(io::Error::other)?
        .flatten();
        let plan = if previous.permission_mode == Some(noa_code_tools::ClaudePermissionMode::Plan) {
            saved.context.plan_draft.as_deref().map(Arc::<str>::from)
        } else {
            saved.context.approved_plan.clone()
        };
        let loaded = resume.activate()?;
        if !self.state.journal.is_saved() && !self.state.history.0.is_empty() {
            self.state.save_managed(
                &managed_sessions::Store::from_environment()?,
                self.config,
                self.background.team_session_id().as_deref(),
                false,
            )?;
        }
        self.background.reset_conversation().await;
        self.runtime
            .permissions
            .restore_session(previous.permission_mode, plan.as_deref())?;
        if let Some(path) = self.state.journal.path() {
            self.directories.set_transcript(path.to_owned());
        }
        self.directories
            .end_session(&self.config.cwd, EndReason::Resume)
            .await;
        let previous = self.previous.take().expect("previous session was selected");
        self.config.system.clone_from(&loaded.config.system);
        self.state
            .switch_conversation(sessions::ConversationState::new(Some(loaded)));
        self.mcp
            .held_skills
            .restore(&self.state.journal.context().mcp_skill_manifests)?;
        if let Some((terminal, channel)) = self.mcp_restore {
            self.background.restore_mcp_tasks(
                &self.state.journal,
                &self.state.history.0,
                self.mcp,
                terminal,
                channel,
            );
        }
        self.background
            .schedules()
            .restore(&self.state.journal.context().scheduled_tasks);
        self.background
            .checklist()
            .restore(self.state.journal.context().task_list.clone());
        self.config.model = previous.model;
        self.config.effort = previous.effort;
        self.config.permissions = self.runtime.permissions.session_name().into();
        self.model_controls
            .session_effort
            .replace(previous.effort_override);
        self.model_controls
            .use_session_model((self.provider, self.api), self.runtime, self.config);
        self.switch_hook_session(
            self.state.journal.path(),
            previous.hook_session_id.as_deref(),
            false,
        );
        self.background
            .checklist()
            .restore_expanded(self.state.journal.context().task_list_expanded);
        self.side_thread.clear();
        self.subagent_followups.clear();
        *self.handoff = None;
        *self.findings = None;
        *self.save_next = false;
        terminal.web_search_limit = previous.web_search_limit;
        if let Some(limits) = &self.api.rate_limits {
            limits.reset();
        }
        terminal.reset_conversation();
        terminal.restore_advisor_pairing(self.state.journal.context());
        self.directories
            .configure_dynamic_sections(&self.config.system, saved_dynamic_context);
        if let Some(prompt) = prompt {
            self.directories.apply_conversation_prompt(prompt, false);
        } else {
            let system = runtime::without_verification_prompt(&self.config.system);
            self.directories.restore_conversation_prompt(
                system,
                self.state
                    .journal
                    .context()
                    .instruction_range
                    .clone()
                    .filter(|range| range.end <= system.len()),
            );
        }
        terminal.restore_file_reads(self.state.journal.context())?;
        self.start_hooks(sdk_hooks::StartSource::Resume, terminal)
            .await;
        if let Some(hooks) = &self.model_controls.switch_hooks {
            hooks.record_usage(self.state.journal.context().usage.clone());
            hooks.resumed(
                self.model_controls.settings,
                self.provider,
                &from_model,
                &self.config.model,
                None,
            );
        }
        if let Some(composer) = composer {
            composer.resume_conversation(self.state);
            composer.set_model(session_model_status(
                self.model_controls,
                self.provider,
                self.config,
            ));
        }
        println!("Resumed previous conversation.");
        Ok(())
    }

    pub(crate) async fn branch(&mut self, name: &str, terminal: &mut Terminal) {
        match self.state.branch(self.config, name) {
            Ok((id, original)) => {
                self.api.advisor_availability.reset_pairing();
                *self.save_next = false;
                self.side_thread.clear();
                if let Err(error) = self.state.record_git_branch(&self.config.cwd) {
                    eprintln!("Cannot save the Git branch: {error}");
                }
                self.switch_hook_session(self.state.journal.path(), Some(&id), true);
                self.start_hooks(sdk_hooks::StartSource::Fork, terminal)
                    .await;
                let name = self.state.journal.name().expect("branch name");
                println!("Switched to branch {name} ({id}).");
                let original = managed_sessions::id_from_transcript(&original)
                    .unwrap_or_else(|| tui::safe_text(&original.to_string_lossy()));
                println!("Original session: {original}");
            }
            Err(error) => eprintln!("Cannot branch conversation: {error}"),
        }
    }
}
