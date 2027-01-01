use super::commands::runs_as_task;
use super::teammates::{TeammateInput, confirm_lead_command, teammate_input};
use super::{Composer, Input};
use crate::tui::commands::{
    COMMANDS, agents_notice, branch_command, chat_command_available, clear_command,
    leaves_closed_conversation, rewind_command, split_command,
};
use crate::tui::directories::show_file_notices;
use crate::tui::editor::QueuedDraft;
use crate::tui::mentions::EditorWorkspace;
use crate::tui::pending_inputs::BackgroundRequest;
use crate::tui::prompt::PromptDisplay;
use crate::tui::prompt_keys::{EditorInput, PromptMode};
use crate::tui::read_editor::{EditorTiming, read_editor};
use crate::tui::status::StatusLine;
use crate::tui::task::Task;
use crate::tui::{command_output, copy, issue_links, status, status_command, transcript};
use crate::{permission_controls, sessions};
use noa_code_core::TokenUsage;
use std::io;
use std::ops::ControlFlow;

impl Composer {
    pub(in crate::tui) fn skill_completions(&self) -> Vec<String> {
        self.skills
            .skills()
            .map(|(name, _)| format!("/{name}"))
            .filter(|name| !COMMANDS.contains(&name.as_str()))
            .chain(self.setup_commands.iter().cloned())
            .collect()
    }

    pub(in crate::tui) fn permissions_name(&self) -> &'static str {
        self.permission_controls
            .as_ref()
            .map_or(self.permissions, permission_controls::Controls::name)
    }

    pub(crate) fn read_task(
        &mut self,
        state: &mut sessions::ConversationState,
        usage: Option<TokenUsage>,
        idle_deadline: Option<std::time::Instant>,
        prompt_suggestion: &mut crate::prompt_suggestions::Draft,
    ) -> io::Result<Option<Input>> {
        if self.exit_requested {
            return Ok(None);
        }
        self.editor.sync_vim(&self.renderer.vim);
        self.set_session_color(state);
        if let Some(recap) = &self.recap {
            recap.validate(self.recap_anchor(state));
        }
        self.bind_recall_recorder(&state.journal);
        if self
            .selected_skill
            .as_deref()
            .is_some_and(|name| !self.skills.user_skill(name))
        {
            self.selected_skill = None;
        }
        state
            .journal
            .set_task_list_expanded(self.background.checklist().expanded())?;
        let closed = state
            .history
            .1
            .as_ref()
            .is_some_and(noa_code_agent::is_conversation_ended);
        if closed {
            self.pending_inputs.lock().drafts.clear();
        }
        let context_full = state.history.1 == Some(noa_code_core::StopReason::ContextExceeded);
        if !context_full && let Some(draft) = self.handoff_draft.take() {
            if draft.has_images() {
                self.editor.restore_history(&draft);
            } else {
                self.editor.insert(&draft.text);
            }
        }
        let workspace = status::workspace(&self.cwd);
        let time_format = self.renderer.time_format();
        let skill_commands = self.skill_completions();
        let mut renderer_notice = self.startup_notice.take();
        loop {
            if !closed && let Some(request) = self.take_background_request() {
                return Ok(Some(match request {
                    BackgroundRequest::Agents => Input::Agents,
                    BackgroundRequest::Command(command) => Input::Task(Task::new(command)),
                }));
            }
            self.show_command_output(&state.notices);
            let mode = self.prompt_mode(context_full);
            let permission_mode = self.permissions_name();
            let native_worktree = self
                .status_worktree
                .as_deref()
                .filter(|_| state.journal.context().worktree.is_none());
            let status = StatusLine {
                state,
                verbose: self.verbose_output.enabled(),
                model: &self.model,
                fast_cooldown: self.fast_cooldown.as_ref(),
                ultrathink: self.ultrathink,
                permissions: permission_mode,
                workspace: &workspace,
                skill: self.selected_skill.as_deref(),
                usage: usage.clone(),
                goal_started_at: self.goal_started_at,
                teammate: self.teammate.as_ref(),
                pr_url_template: self.pr_url_template.clone(),
                max_prose_width: self.renderer.max_prose_width(),
                time_format: &time_format,
                footer_links: self
                    .footer_links
                    .as_ref()
                    .filter(|_| self.teammate.is_none()),
                branch: status::BranchFooter::new(
                    self.branch_footer.as_deref(),
                    &self.cwd,
                    self.permission_controls
                        .as_ref()
                        .filter(|_| self.teammate.is_none()),
                    &self.background,
                ),
                command: self
                    .status_metadata
                    .as_ref()
                    .filter(|_| self.teammate.is_none())
                    .map(|metadata| status_command::Frame {
                        runner: &self.status_command,
                        directories: &self.directories,
                        cwd: &self.cwd,
                        input: metadata.input(&self.cwd, state, usage.as_ref(), native_worktree),
                        permission_mode,
                        native_worktree: native_worktree.map(|worktree| worktree.root.as_path()),
                        timer: state.journal.session_timer(),
                        rate_limits: metadata.rate_limits.as_ref(),
                    }),
            };
            self.maybe_open_diff();
            let display = self.prompt_display(state, &renderer_notice);
            let external_editor_reference = if !self.renderer.external_editor_context() {
                None
            } else if self.viewing_teammate() {
                self.teammate_editor_reference()
            } else {
                copy::response(&state.history.0, 0)
            };
            let editor = if let Some(teammate) = &self.teammate {
                self.teammate_editors
                    .entry(teammate.id.clone())
                    .or_default()
            } else {
                &mut self.editor
            };
            let queued = self.pending_inputs.lock().drafts.pop_front();
            let mut queued_diff = queued.as_ref().map(|draft| draft.diff.clone());
            let mut ide_selection = queued
                .as_ref()
                .map(|draft| draft.ide_selection.clone())
                .unwrap_or_default();
            let input = if let Some(draft) = queued {
                prompt_suggestion.dismiss();
                Some(if draft.command_binding {
                    EditorInput::Command(draft.text)
                } else {
                    EditorInput::Draft(draft, None)
                })
            } else {
                let suggestion = (!closed && !context_full && self.teammate.is_none())
                    .then_some(&mut *prompt_suggestion);
                let file_suggestion = self.directories.file_suggestion();
                read_editor(
                    editor,
                    mode,
                    Some(&status),
                    (&skill_commands, Some(&self.mcp), self.advisor_enabled),
                    Some(EditorWorkspace {
                        cwd: &self.cwd,
                        ide: self.ide.as_ref().filter(|_| self.teammate.is_none()),
                        permissions: self
                            .permission_controls
                            .as_ref()
                            .map(permission_controls::Controls::rules),
                        launch_roots: &self.launch_roots,
                        respect_gitignore: self.renderer.file_mentions_respect_gitignore(),
                        external_editor_reference: external_editor_reference.as_deref(),
                        file_suggestion: file_suggestion.as_deref(),
                    }),
                    Some((&self.background, &self.directories)),
                    Some(EditorTiming::Idle(
                        idle_deadline.filter(|_| self.teammate.is_none()),
                        self.recap.as_deref(),
                        display.as_ref(),
                        &self.renderer.wheel,
                        suggestion,
                    )),
                )?
            };
            state
                .journal
                .set_task_list_expanded(self.background.checklist().expanded())?;
            let Some(input) = input else {
                if self.teammate.take().is_some() {
                    return Ok(Some(Input::Background));
                }
                return Ok(None);
            };
            let mut typed_plugin_install = false;
            let task = match input {
                EditorInput::Recap(summary) => {
                    println!("Recap · {summary}");
                    continue;
                }
                EditorInput::Draft(mut draft, notice) => {
                    draft.ide_selection.submit(self.ide.as_ref());
                    if let Some(notice) = notice {
                        println!("{notice}");
                    }
                    if draft.has_images() {
                        if closed {
                            println!("{}", noa_code_agent::CONVERSATION_CLOSED);
                            self.editor.restore_history(&draft);
                            continue;
                        }
                        if self.viewing_teammate() {
                            println!("Switch to the lead to send images.");
                            self.editor.restore_history(&draft);
                            continue;
                        }
                        if context_full {
                            self.hold_for_handoff(draft);
                            continue;
                        }
                        let diff = queued_diff
                            .take()
                            .unwrap_or_else(|| self.take_prompt_diff(&draft.text));
                        let mut task = Task::from_terminal_draft(draft);
                        task.prompt_diff = diff.map(Box::new);
                        return Ok(Some(Input::Task(task)));
                    }
                    typed_plugin_install = draft.typed_plugin_install_prefix();
                    ide_selection = draft.ide_selection;
                    draft.text
                }
                EditorInput::Command(command) => {
                    if !chat_command_available(&command, &self.skills, Some(&self.mcp)) {
                        continue;
                    }
                    command
                }
                EditorInput::Rewind
                | EditorInput::Agents
                | EditorInput::Thinking
                | EditorInput::CyclePermissions
                | EditorInput::ToggleChecklist
                | EditorInput::TeamPanel
                    if closed =>
                {
                    println!("{}", noa_code_agent::CONVERSATION_CLOSED);
                    continue;
                }
                EditorInput::Thinking if self.viewing_teammate() => {
                    println!("Switch to the lead to change its thinking settings.");
                    continue;
                }
                EditorInput::Thinking => return Ok(Some(Input::Thinking)),
                EditorInput::Agents if self.left_arrow_opens_agents => {
                    return Ok(Some(Input::Agents));
                }
                EditorInput::Agents => continue,
                EditorInput::TeamPanel => {
                    self.select_teammate()?;
                    return Ok(Some(Input::Background));
                }
                EditorInput::ToggleChecklist => {
                    let checklist = self.background.checklist();
                    checklist.toggle_expanded();
                    state.journal.set_task_list_expanded(checklist.expanded())?;
                    continue;
                }
                EditorInput::Transcript => {
                    if let Some(input) = self.open_transcript(state, &time_format)? {
                        return Ok(Some(input));
                    }
                    continue;
                }
                EditorInput::Background => return Ok(Some(Input::Background)),
                EditorInput::FileNotice => {
                    show_file_notices(&self.directories);
                    continue;
                }
                EditorInput::DeadlineElapsed => return Ok(Some(Input::IdleDeadline)),
                EditorInput::Rewind => {
                    if self.teammate.is_none() || confirm_lead_command("/rewind")? {
                        return Ok(Some(Input::Rewind(String::new())));
                    }
                    continue;
                }
                EditorInput::CyclePermissions => {
                    self.cycle_permissions();
                    command_output::discard();
                    continue;
                }
            };
            let input = task.trim();
            self.reported_command = input.lines().next().map(str::to_owned);
            command_output::begin_input(self.reported_command.as_deref().unwrap_or_default());
            renderer_notice = None;
            if self.run_view_command(input, state, &time_format, &mut renderer_notice)? {
                continue;
            }
            if closed
                && !input.split_whitespace().next().is_some_and(|command| {
                    leaves_closed_conversation(command)
                        || matches!(command, "/help" | "/exit" | "/quit")
                })
            {
                println!("{}", noa_code_agent::CONVERSATION_CLOSED);
                continue;
            }
            if self.slash_commands && split_command(input).0 == "/team" {
                self.select_teammate()?;
                return Ok(Some(Input::Background));
            }
            if self.send_addressed_teammate_prompt(&task) {
                return Ok(Some(Input::Background));
            }
            if self.viewing_teammate() {
                let destination = if self.slash_commands {
                    teammate_input(input)
                } else {
                    TeammateInput::Prompt
                };
                match destination {
                    TeammateInput::Prompt => {
                        if !input.is_empty() {
                            self.send_teammate_prompt(task);
                        }
                        return Ok(Some(Input::Background));
                    }
                    TeammateInput::LeadModel => {
                        println!("Switch to the lead to change its model settings.");
                        continue;
                    }
                    TeammateInput::ConfirmLead
                        if !confirm_lead_command(split_command(input).0)? =>
                    {
                        continue;
                    }
                    _ => {}
                }
            }
            if crate::shell_mode::command(input).is_some() {
                return Ok(Some(Input::Task(Task::from_terminal(task))));
            }
            if !self.slash_commands && !closed {
                if input.is_empty() {
                    continue;
                }
                if context_full {
                    self.editor.remember(task.clone());
                    self.hold_for_handoff(QueuedDraft::plain(task));
                    continue;
                }
                let mut task = Task::new(task);
                task.set_ide_selection(ide_selection);
                task.prompt_diff = queued_diff
                    .unwrap_or_else(|| self.take_prompt_diff(&task.text))
                    .map(Box::new);
                return Ok(Some(Input::Task(task)));
            }
            if let Some(name) = clear_command(input) {
                return Ok(Some(Input::Clear(name.to_owned())));
            }
            if let Some(name) = branch_command(input) {
                return Ok(Some(Input::Branch(name.to_owned())));
            }
            if let Some((_, argument)) = rewind_command(input) {
                return Ok(Some(Input::Rewind(argument.to_owned())));
            }
            if let Some(notice) = agents_notice(input) {
                super::super::print_report(Some("Subagents"), notice)?;
                continue;
            }
            let plugin_command = crate::plugins::slash_command(input).is_some();
            if runs_as_task(input, plugin_command) {
                let task = if plugin_command && typed_plugin_install {
                    Task::from_terminal(task)
                } else {
                    Task::new(task)
                };
                return Ok(Some(Input::Task(task)));
            }
            if let ControlFlow::Break(input) =
                self.run_builtin_command(task, context_full, ide_selection, queued_diff)?
            {
                return Ok(input);
            }
        }
    }

    fn show_command_output(&mut self, notices: &transcript::Notices) {
        let command = self.reported_command.take();
        command_output::begin_input("");
        if !self.fullscreen() || self.teammate.is_some() {
            command_output::discard();
        } else if let Some(output) = command_output::take() {
            match command {
                Some(command) if command.starts_with('/') => {
                    notices.push_command(&command, &output)
                }
                Some(command) if command.starts_with('!') => {
                    notices.push(&command, &output, transcript::Tone::Info);
                }
                _ => notices.push("Notice", &output, transcript::Tone::Info),
            }
        }
    }

    fn prompt_mode(&self, context_full: bool) -> PromptMode {
        match (
            context_full && !self.viewing_teammate(),
            self.slash_commands,
        ) {
            (true, true) => PromptMode::ContextFull,
            (true, false) => PromptMode::ContextFullWithoutCommands,
            (false, true) => PromptMode::Task,
            (false, false) => PromptMode::TaskWithoutCommands,
        }
    }

    fn prompt_display(
        &self,
        state: &sessions::ConversationState,
        notice: &Option<String>,
    ) -> Option<PromptDisplay> {
        if self.teammate.is_some() {
            None
        } else if self.focused() {
            Some(PromptDisplay::Focus(
                transcript::Transcript::from_state(state)
                    .with_max_prose_width(self.renderer.max_prose_width())
                    .focus_content(),
                notice.clone(),
                self.renderer.copy_on_select(),
            ))
        } else if self.renderer.fullscreen() {
            let transcript = self.live_transcript(state, None);
            transcript.set_issue_host(issue_links::Host::for_directory(&self.cwd));
            Some(PromptDisplay::Fullscreen {
                transcript: Some(transcript),
                verbose: self.verbose_output.enabled(),
                scroll: self.fullscreen_scroll.clone(),
                auto_scroll: self.renderer.auto_scroll(),
                copy_on_select: self.renderer.copy_on_select(),
                notice: notice.clone(),
                diff_panel: self.diff_panel.clone(),
            })
        } else {
            None
        }
    }

    pub(in crate::tui) fn prepare_task(&mut self, task: String) -> Option<Input> {
        let mut task = Task::from_terminal(task);
        task.selected_skill = self.selected_skill.clone();
        if !self.directories.has_prompt_hooks()
            && let Err(error) = task.apply_project_skill(&self.skills)
        {
            eprintln!("Cannot load skill: {error}");
            self.editor.insert(&task.text);
            return None;
        }
        self.selected_skill = None;
        if self.renderer.auto_scroll() {
            self.fullscreen_scroll
                .lock()
                .expect("fullscreen scroll")
                .action = transcript::ScrollAction::End;
        }
        Some(Input::Task(task))
    }
}
