use super::editor::{Editor, QueuedDraft};
use super::pending_inputs::{BackgroundRequest, PendingInputState, PendingInputs};
use super::session_color::session_color;
use super::status_command::{
    Live as WorkingStatus, Metadata as StatusMetadata, Worktree as StatusWorktree,
};
use super::task::Task;
use super::terminal_events::SessionFocus;
use super::{
    copy, diff_panel, failure, footer_links, screen_reader, status, status_command,
    terminal_options, transcript,
};
use crate::settings::DirectorySettings;
use crate::{background_tasks, permission_controls, recap, sessions};
use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::Color;
use crossterm::terminal;
use noa_code_anthropic::FastModeCooldown;
use noa_code_core::TokenUsage;
use noa_code_tools::ContextFiles;
use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

mod commands;
mod diff;
mod read_task;
mod summary;
mod teammates;
#[cfg(test)]
mod tests;

pub(crate) const CONTEXT_FULL_HINT: &str = "Context full · use /compact or /handoff";
pub(crate) const CONTEXT_FULL_RESTART_HINT: &str =
    "Context full · restart with --resume and --handoff";

pub(crate) struct Composer {
    pub(super) editor: Editor,
    pub(super) model: String,
    pub(super) fast_cooldown: Option<FastModeCooldown>,
    pub(super) ultrathink: bool,
    pub(super) permissions: &'static str,
    pub(super) cwd: PathBuf,
    pub(super) skills: ContextFiles,
    pub(super) directories: DirectorySettings,
    pub(super) slash_commands: bool,
    pub(super) advisor_enabled: bool,
    pub(super) setup_commands: Vec<String>,
    pub(super) verbose_output: crate::settings::VerboseOutput,
    pub(super) focus_view: crate::settings::FocusView,
    pub(super) renderer: crate::settings::TerminalRenderer,
    pub(super) hide_workspace: bool,
    pub(super) fullscreen_scroll: Arc<Mutex<transcript::FullscreenScroll>>,
    pub(super) diff_panel: diff_panel::Shared,
    pub(super) diff_workspace: Option<Arc<crate::review::comparison::Workspace>>,
    pub(super) left_arrow_opens_agents: bool,
    pub(super) background_request: Option<BackgroundRequest>,
    pub(crate) turn_pause: Option<noa_code_agent::Interrupt>,
    pub(super) selected_skill: Option<String>,
    pub(super) handoff_draft: Option<QueuedDraft>,
    pub(super) session_choices: Vec<PathBuf>,
    pub(super) pending_inputs: PendingInputs,
    pub(super) ide: Option<crate::ide::Session>,
    pub(super) mcp: crate::mcp::Connections,
    pub(super) permission_controls: Option<permission_controls::Controls>,
    pub(super) launch_roots: Vec<(PathBuf, PathBuf)>,
    pub(super) background: background_tasks::Tasks,
    pub(super) teammate: Option<background_tasks::Job>,
    pub(super) teammate_editors: BTreeMap<String, Editor>,
    pub(super) session_color: Option<Color>,
    pub(super) status_command: Box<std::cell::RefCell<status_command::Runner>>,
    pub(super) status_metadata: Option<Box<StatusMetadata>>,
    pub(super) status_worktree: Option<Box<StatusWorktree>>,
    pub(super) startup_notice: Option<String>,
    pub(super) reported_command: Option<String>,
    pub(super) held_command: Option<String>,
    pub(super) code_mode_status: Option<String>,
    pub(super) working_status: Option<WorkingStatus>,
    pub(super) working_editor_reference: Option<String>,
    pub(crate) working_context: Option<crate::context_view::Live>,
    pub(crate) exit_requested: bool,
    pub(super) goal_started_at: Option<Instant>,
    pub(crate) goal_turn: Option<crate::goal::TurnControl>,
    pub(super) branch_footer: Option<Box<std::cell::RefCell<status::BranchFooterState>>>,
    pub(super) pr_url_template: Option<Arc<str>>,
    pub(super) footer_links: Option<footer_links::Shared>,
    pub(super) recap: Option<Box<recap::Automatic>>,
}

pub(super) struct SessionSummary {
    pub(super) name: Option<String>,
    pub(super) has_history: bool,
    pub(super) last_turn: String,
    pub(super) is_saved: bool,
    pub(super) path: Option<std::path::PathBuf>,
    pub(super) last_exchange: Option<(String, Option<String>)>,
}

impl SessionSummary {
    pub(super) fn new(state: &sessions::ConversationState, slash_commands: bool) -> Self {
        let last_turn = match state.history.1.as_ref() {
            Some(noa_code_core::StopReason::ContextExceeded) if slash_commands => {
                CONTEXT_FULL_HINT.into()
            }
            Some(noa_code_core::StopReason::ContextExceeded) => CONTEXT_FULL_RESTART_HINT.into(),
            Some(noa_code_core::StopReason::Failed(reason)) => {
                format!("Failed · {}", failure::short(reason))
            }
            _ => sessions::state(
                &state.history.0,
                state.history.1.as_ref(),
                state.report.is_some(),
            ),
        };
        Self {
            name: state.journal.name(),
            has_history: !state.history.0.is_empty(),
            last_turn,
            is_saved: state.journal.is_saved(),
            path: state.journal.path().map(std::path::Path::to_path_buf),
            last_exchange: last_exchange(&state.history.0, state.journal.task_inputs()),
        }
    }
}

fn last_exchange(
    messages: &[noa_code_core::Message],
    inputs: &[Option<noa_code_agent::TaskInput>],
) -> Option<(String, Option<String>)> {
    let task = sessions::user_tasks(messages, inputs).pop()?;
    let start = messages
        .iter()
        .rposition(noa_code_core::Message::has_user_input)?;
    let reply = messages[start..]
        .iter()
        .rev()
        .filter(|message| message.role == noa_code_core::Role::Assistant)
        .map(|message| noa_code_agent::response_text(&message.blocks))
        .find(|text| !text.trim().is_empty());
    Some((task, reply))
}

pub(crate) enum Input {
    Task(Task),
    Agents,
    Thinking,
    Background,
    TeammateTranscript,
    IdleDeadline,
    Resume(Option<PathBuf>),
    Rename(String),
    Peers(String),
    Clear(String),
    Branch(String),
    Rewind(String),
    Save(PathBuf),
    Export(String),
    Review,
    SecurityReview,
    Handoff(Option<PathBuf>),
}

impl Composer {
    pub(crate) fn new(
        model: String,
        permissions: &'static str,
        history: Vec<String>,
        cwd: PathBuf,
        skills: ContextFiles,
    ) -> Self {
        Self {
            editor: Editor::new(history),
            model,
            fast_cooldown: None,
            ultrathink: false,
            permissions,
            cwd,
            skills,
            directories: DirectorySettings::default(),
            slash_commands: true,
            advisor_enabled: true,
            setup_commands: Vec::new(),
            verbose_output: Default::default(),
            focus_view: Default::default(),
            renderer: Default::default(),
            hide_workspace: false,
            fullscreen_scroll: Default::default(),
            diff_panel: Default::default(),
            diff_workspace: None,
            left_arrow_opens_agents: true,
            background_request: None,
            turn_pause: None,
            selected_skill: None,
            handoff_draft: None,
            session_choices: Vec::new(),
            pending_inputs: PendingInputs::default(),
            ide: None,
            mcp: crate::mcp::Connections::default(),
            permission_controls: None,
            launch_roots: Vec::new(),
            background: background_tasks::Tasks::default(),
            teammate: None,
            teammate_editors: BTreeMap::new(),
            session_color: None,
            status_command: Box::default(),
            status_metadata: None,
            status_worktree: None,
            startup_notice: None,
            reported_command: None,
            held_command: None,
            code_mode_status: None,
            working_status: None,
            working_editor_reference: None,
            working_context: None,
            exit_requested: false,
            goal_started_at: None,
            goal_turn: None,
            branch_footer: None,
            pr_url_template: None,
            footer_links: None,
            recap: None,
        }
    }

    pub(crate) fn with_slash_commands(mut self, enabled: bool, advisor_enabled: bool) -> Self {
        self.slash_commands = enabled;
        self.advisor_enabled = advisor_enabled;
        self
    }

    pub(crate) fn with_setup_commands(mut self, commands: Vec<String>) -> Self {
        self.setup_commands = commands;
        self
    }

    pub(crate) fn with_fast_cooldown(mut self, cooldown: Option<FastModeCooldown>) -> Self {
        self.fast_cooldown = cooldown;
        self
    }

    pub(crate) fn with_status_worktree(mut self, worktree: Option<StatusWorktree>) -> Self {
        self.status_worktree = worktree.map(Box::new);
        self
    }

    pub(crate) fn with_pull_request_links(
        mut self,
        settings: &crate::settings::Settings,
        trusted: bool,
    ) -> Self {
        self.pr_url_template = settings.pr_url_template().map(Arc::from);
        if trusted {
            self.branch_footer = Some(Box::new(std::cell::RefCell::new(
                status::BranchFooterState::new(settings, self.pr_url_template.clone()),
            )));
        }
        self
    }

    pub(crate) fn set_footer_links(&mut self, links: Option<footer_links::Shared>) {
        self.footer_links = links;
    }

    pub(crate) fn live_transcript(
        &self,
        state: &sessions::ConversationState,
        input: Option<&Task>,
    ) -> transcript::Live {
        transcript::Live::new(state, input)
            .with_fullscreen_edit_reviews(self.renderer.fullscreen() && !self.focused())
            .with_pr_url_template(self.pr_url_template.clone())
            .with_max_prose_width(self.renderer.max_prose_width())
            .with_time_format(self.renderer.time_format())
    }

    pub(super) fn transcript_view(&self) -> transcript::View {
        transcript::View::conversation(
            self.verbose_output.enabled(),
            self.renderer.copy_on_select(),
            self.renderer.fullscreen(),
        )
        .with_wheel(&self.renderer.wheel)
        .with_peer_inbox(
            self.mcp
                .peers
                .as_ref()
                .filter(|_| !self.viewing_teammate())
                .cloned(),
        )
    }

    pub(crate) fn live_shell_transcript(
        &self,
        state: &sessions::ConversationState,
        prompt: &str,
    ) -> Option<(transcript::Live, transcript::LiveShell)> {
        (self.renderer.fullscreen() && !self.focused() && self.teammate.is_none()).then(|| {
            if self.renderer.auto_scroll() {
                self.fullscreen_scroll
                    .lock()
                    .expect("fullscreen scroll")
                    .action = transcript::ScrollAction::End;
            }
            let transcript = self.live_transcript(state, None);
            let shell = transcript.start_shell(prompt);
            (transcript, shell)
        })
    }

    pub(crate) fn with_agents_shortcut(mut self, enabled: bool) -> Self {
        self.left_arrow_opens_agents = enabled;
        self
    }

    pub(crate) fn turn_inputs(&self) -> Option<PendingInputs> {
        (self.selected_skill.is_none() && !self.viewing_teammate())
            .then(|| self.pending_inputs.clone())
    }

    pub(crate) fn has_queued_input(&self) -> bool {
        !self.pending_inputs.lock().drafts.is_empty()
    }

    pub(crate) fn take_background_request(&mut self) -> Option<BackgroundRequest> {
        if matches!(self.background_request, Some(BackgroundRequest::Command(_)))
            && !self.pending_inputs.lock().drafts.is_empty()
        {
            return None;
        }
        let request = self.background_request.take()?;
        if self.editor.text().is_empty() && self.handoff_draft.is_none() {
            return Some(request);
        }
        println!("Backgrounding cancelled because there is an unsent draft.");
        None
    }

    pub(crate) fn with_ide(mut self, ide: Option<crate::ide::Session>) -> Self {
        self.ide = ide;
        self
    }

    pub(crate) fn queued_background_prompts(&self) -> Option<Vec<crate::ide::CarriedPrompt>> {
        let inputs = self.pending_inputs.lock();
        PendingInputs::can_move_with_session(
            &inputs.drafts,
            self.turn_inputs().is_some(),
            self.slash_commands,
        )
        .then(|| {
            inputs
                .drafts
                .iter()
                .map(|draft| crate::ide::CarriedPrompt {
                    text: draft.text.clone(),
                    selection: crate::ide::PromptSelection::Submitted(
                        self.ide.as_ref().and_then(|ide| {
                            ide.permitted_selection(&draft.ide_selection, &self.cwd)
                        }),
                    ),
                })
                .collect()
        })
    }

    pub(crate) fn with_verbose_output(mut self, output: crate::settings::VerboseOutput) -> Self {
        self.verbose_output = output;
        self
    }

    pub(crate) fn with_focus_view(mut self, focus: crate::settings::FocusView) -> Self {
        self.focus_view = focus;
        self
    }

    pub(crate) fn with_terminal_renderer(
        mut self,
        renderer: crate::settings::TerminalRenderer,
    ) -> Self {
        self.renderer = renderer;
        self.hide_workspace = terminal_options::options().hide_cwd;
        self
    }

    pub(super) fn focused(&self) -> bool {
        self.teammate.is_none() && self.focus_view.enabled() && self.renderer.focus_available()
    }

    pub(crate) fn fullscreen(&self) -> bool {
        self.renderer.fullscreen() || self.focused()
    }

    pub(crate) fn lays_out_command_results(&self) -> bool {
        self.fullscreen() || (io::stdout().is_terminal() && !screen_reader::enabled())
    }

    pub(crate) fn show_startup_notice(&mut self, notice: String) {
        if self.fullscreen() {
            if let Some(pending) = &mut self.startup_notice {
                pending.push('\n');
                pending.push_str(&notice);
            } else {
                self.startup_notice = Some(notice);
            }
        } else {
            println!("{notice}");
        }
    }

    pub(crate) fn with_mcp(mut self, connections: crate::mcp::Connections) -> Self {
        self.mcp = connections;
        self
    }

    pub(crate) fn with_directory_settings(mut self, settings: DirectorySettings) -> Self {
        self.directories = settings;
        self
    }

    pub(crate) fn with_permission_controls(
        mut self,
        controls: permission_controls::Controls,
    ) -> Self {
        self.permission_controls = Some(controls);
        self
    }

    pub(crate) fn with_file_mentions(mut self, launch_roots: Vec<(PathBuf, PathBuf)>) -> Self {
        self.launch_roots = launch_roots;
        self
    }

    pub(crate) fn set_permission_controls(&mut self, controls: permission_controls::Controls) {
        self.permission_controls = Some(controls);
    }

    pub(crate) fn set_background_tasks(&mut self, tasks: background_tasks::Tasks) {
        self.background = tasks;
    }

    pub(crate) fn refresh_branch_after(&self, command: &str) {
        self.background.refresh_branch_after(command);
    }

    pub(crate) fn enable_recap(&mut self, enabled: bool) -> io::Result<()> {
        if self.slash_commands
            && io::stdout().is_terminal()
            && io::stderr().is_terminal()
            && std::env::var_os("TERM").as_deref() != Some(std::ffi::OsStr::new("dumb"))
        {
            self.recap = Some(Box::new(recap::Automatic::new(
                SessionFocus::start()?,
                enabled,
            )));
        }
        Ok(())
    }

    pub(crate) fn set_recap_preference(&self, enabled: bool) {
        if let Some(recap) = &self.recap {
            recap.set_enabled(enabled);
        }
    }

    pub(crate) fn arm_recap(
        &self,
        state: &sessions::ConversationState,
        finished: Instant,
        client: impl FnOnce() -> Box<dyn noa_code_core::ModelClient>,
    ) {
        if let Some(recap) = &self.recap
            && recap::eligible(&state.history.0)
            && let Some(input) =
                recap::Input::from_history(&state.history.0, state.journal.compaction())
        {
            recap.arm(self.recap_anchor(state), finished, input, client());
        }
    }

    pub(super) fn recap_anchor(&self, state: &sessions::ConversationState) -> (u64, usize) {
        (
            self.directories.hook_session_generation(),
            state.history.0.len(),
        )
    }

    pub(crate) fn cancel_recap(&self) {
        if let Some(recap) = &self.recap {
            recap.cancel();
        }
    }

    pub(crate) fn show_session(
        &self,
        state: &sessions::ConversationState,
        details: bool,
    ) -> io::Result<()> {
        self.show_session_details(state, details, None)
    }

    pub(crate) fn show_session_details(
        &self,
        state: &sessions::ConversationState,
        details: bool,
        cloud: Option<&crate::providers::CloudStatus>,
    ) -> io::Result<()> {
        let summary = SessionSummary::new(state, self.slash_commands);
        if details && self.fullscreen() {
            let report = self.status_contents(&summary, cloud)?;
            return transcript::Transcript::open_report("Session status", &report);
        }
        let (columns, rows) = terminal::size().unwrap_or((80, 24));
        let mut out = io::stdout().lock();
        if !details {
            queue!(out, MoveTo(0, rows.saturating_sub(1)))?;
        }
        self.session_summary(
            &mut out,
            usize::from(columns.saturating_sub(1).max(1)),
            &summary,
            details,
            cloud,
        )?;
        out.flush()
    }

    pub(crate) fn set_model(&mut self, (model, cooldown): (String, Option<FastModeCooldown>)) {
        self.model = model;
        self.fast_cooldown = cooldown;
    }

    pub(crate) fn set_ultrathink(&mut self, enabled: bool) {
        self.ultrathink = enabled;
    }

    pub(crate) fn set_code_mode_status(&mut self, status: Option<String>) {
        self.code_mode_status = status;
    }

    pub(crate) fn set_status_metadata(&mut self, mut metadata: StatusMetadata) -> io::Result<()> {
        if metadata.session_id.is_empty() {
            metadata.session_id = self
                .status_metadata
                .as_ref()
                .filter(|old| old.generation == metadata.generation)
                .map_or_else(crate::managed_sessions::random_session_id, |old| {
                    Ok(old.session_id.clone())
                })?;
        }
        self.status_metadata = Some(Box::new(metadata));
        Ok(())
    }

    pub(crate) fn prepare_working_status(
        &mut self,
        state: &sessions::ConversationState,
        usage: Option<TokenUsage>,
    ) -> Option<WorkingStatus> {
        self.editor.sync_vim(&self.renderer.vim);
        self.working_editor_reference = self
            .renderer
            .external_editor_context()
            .then(|| copy::response(&state.history.0, 0))
            .flatten();
        self.working_status = self.status_metadata.as_deref().map(|metadata| {
            let native_worktree = self
                .status_worktree
                .as_deref()
                .filter(|_| state.journal.context().worktree.is_none());
            WorkingStatus::new(
                metadata,
                &self.cwd,
                state,
                SessionSummary::new(state, self.slash_commands),
                usage,
                native_worktree,
            )
        });
        self.working_status.clone()
    }

    pub(crate) fn set_session_color(&mut self, state: &sessions::ConversationState) {
        self.session_color = session_color(state);
    }

    pub(crate) fn set_goal_started_at(&mut self, started_at: Option<Instant>) {
        self.goal_started_at = started_at;
    }

    pub(crate) fn reset_conversation(&mut self) {
        self.cancel_recap();
        self.working_editor_reference = None;
        self.goal_started_at = None;
        *self.fullscreen_scroll.lock().expect("fullscreen scroll") = Default::default();
        let mut panel = self.diff_panel.lock().expect("diff panel");
        panel.close();
        panel.asked = None;
        drop(panel);
        if let Some(workspace) = &self.diff_workspace {
            let rules = self
                .permission_controls
                .as_ref()
                .map(permission_controls::Controls::rules);
            workspace.reset(rules);
        }
        self.editor.begin_conversation(&self.cwd);
        self.handoff_draft = None;
        self.selected_skill = None;
        self.teammate = None;
        self.teammate_editors.clear();
    }

    pub(crate) fn resume_conversation(&mut self, state: &sessions::ConversationState) {
        self.reset_conversation();
        *self.pending_inputs.lock() = PendingInputState::default();
        self.editor.load_conversation_history(state);
    }

    pub(crate) fn bind_recall_recorder(&mut self, journal: &noa_code_agent::SessionJournal) {
        self.editor.bind_session_journal(journal);
    }

    pub(crate) fn restore_draft(&mut self, prompt: &str) {
        self.handoff_draft = None;
        self.editor.replace_text(prompt);
    }

    pub(crate) fn restore_interrupted_prompt(&mut self, prompt: &Task) {
        if self.editor.text().is_empty() && self.handoff_draft.is_none() {
            if let Some(clipboard) = &prompt.clipboard {
                self.editor.restore_history(&clipboard.draft);
            } else {
                self.restore_draft(&prompt.text);
            }
        }
    }

    pub(crate) fn remember_task(&mut self, task: &Task) {
        self.editor.remember_task(task);
    }

    pub(crate) fn remember_shell(&mut self, command: &str, prompt: String) {
        self.editor.remember_shell(command, prompt);
    }
}
