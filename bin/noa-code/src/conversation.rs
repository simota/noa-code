use std::io;
use std::path::{Path, PathBuf};

use noa_code_agent::SessionConfig;
use noa_code_tools::ClaudePermissionMode;

use crate::approval_dialog::approve_action_tui;
use crate::plugin_reload::PluginReload;
use crate::print_notices::session_recap;
use crate::providers::{Api, Backend};
use crate::runtime::{Runtime, Terminal};
use crate::settings::DirectorySettings;
use crate::startup_input::session_start_input;
use crate::tui::notification_channel::NotificationChannel;
use crate::{
    agent_profiles, background_tasks, config_controls, managed_sessions, mcp, model_controls,
    model_switch_hooks, sdk_hooks, sessions, shell_mode, side_questions, tui, web_tools,
};

pub(crate) use background::{
    background_prompt, idle_background, record_background_context, show_tasks, transfer_background,
};
pub(crate) use fork::ForkSource;
mod background;
mod code_review;
mod configuration;
mod fork;
mod idle;
mod lifecycle;
mod reports;
mod rewind;
mod workflow_commands;

pub(crate) struct Conversation<'a, 'settings> {
    pub(crate) state: &'a mut sessions::ConversationState,
    pub(crate) previous: &'a mut Option<PreviousConversation>,
    pub(crate) handoff: &'a mut Option<String>,
    pub(crate) config: &'a mut SessionConfig,
    pub(crate) runtime: &'a mut Runtime,
    pub(crate) permission_rules: &'a noa_code_tools::PermissionRules,
    pub(crate) model_controls: &'a mut model_controls::Controls<'settings>,
    pub(crate) config_controls: &'a mut config_controls::Controls<'settings>,
    pub(crate) provider: Backend,
    pub(crate) api: &'a Api,
    pub(crate) mcp: &'a mcp::Connections,
    pub(crate) mcp_restore: Option<(Option<bool>, NotificationChannel)>,
    pub(crate) reviewer: (Backend, Option<&'a str>),
    pub(crate) findings: &'a mut Option<String>,
    pub(crate) save_next: &'a mut bool,
    pub(crate) first_session_id: &'a mut Option<String>,
    pub(crate) automatic_storage: bool,
    pub(crate) respond_to_bash_commands: bool,
    pub(crate) background_shell: bool,
    pub(crate) shell_tool: Option<&'a noa_code_tools::Bash>,
    pub(crate) context_files: &'a noa_code_tools::ContextFiles,
    pub(crate) plugin_reload: &'a PluginReload<'a>,
    pub(crate) directories: &'a DirectorySettings,
    pub(crate) side_thread: &'a mut side_questions::Threads,
    pub(crate) subagent_followups: &'a agent_profiles::Followups,
    pub(crate) background: &'a background_tasks::Tasks,
}

pub(crate) struct PreviousConversation {
    web_search_limit: Option<web_tools::SearchLimit>,
    path: PathBuf,
    model: String,
    effort: String,
    effort_override: Option<String>,
    permission_mode: Option<ClaudePermissionMode>,
    hook_session_id: Option<String>,
}

impl Conversation<'_, '_> {
    pub(crate) async fn show_recap(&self) {
        println!("{}", session_recap(&self.runtime.agent, self.state).await);
    }

    fn hook_start_input(&self, session_id: &str) -> serde_json::Value {
        let mut input = session_start_input(
            session_id,
            &self.config.cwd,
            &self.state.journal,
            &self.runtime.permissions,
            self.config,
        );
        if self.state.journal.path().is_none() {
            input["transcript_path"] =
                self.directories.start_input(&self.config.cwd)["transcript_path"].clone();
        }
        input
    }

    fn effective_model(&self) -> String {
        model_switch_hooks::effective_model(
            self.model_controls.settings,
            self.provider,
            &self.config.model,
            self.runtime.permissions.planning(),
        )
    }

    pub(crate) async fn run_shell(
        &mut self,
        command: &str,
        mut composer: Option<&mut tui::Composer>,
        terminal: &mut Terminal,
    ) -> io::Result<bool> {
        let input =
            self.hook_start_input(self.directories.session_id().as_deref().unwrap_or_default());
        let shell = sdk_hooks::MainShell {
            directories: self.directories.clone(),
            input,
            sdk: None,
        };
        let before = self.state.history.0.len();
        if let Some(composer) = composer.as_deref_mut() {
            composer.bind_recall_recorder(&self.state.journal);
        }
        let background = (self.background_shell && composer.is_some()).then_some(self.background);
        let respond = shell_mode::run(
            command,
            self.shell_tool.cloned(),
            &self.runtime.agent.cx,
            shell,
            (self.state, terminal.file_read_state.clone()),
            composer.as_deref_mut(),
            (self.respond_to_bash_commands, background),
        )
        .await?;
        if composer.is_none()
            && tui::plain::Composer::available()
            && self.state.history.0.len() != before
        {
            terminal.plain.prepare_history(
                self.state,
                &self.config.cwd,
                self.model_controls.settings,
            );
            terminal.plain.remember_shell(command);
        }
        if *self.save_next && self.state.history.0.len() != before {
            self.save_initial_managed()?;
        } else if self.state.journal.is_saved() && self.state.history.0.len() != before {
            self.state.record_git_branch(&self.config.cwd)?;
        }
        Ok(respond)
    }

    fn first_save_id(&self) -> Option<String> {
        self.background
            .team_session_id()
            .or_else(|| self.directories.session_id())
            .or_else(|| self.first_session_id.clone())
    }

    fn save_initial_managed(&mut self) -> io::Result<()> {
        let id = self.first_save_id();
        self.state.save_managed(
            &managed_sessions::Store::from_environment()?,
            self.config,
            id.as_deref(),
            false,
        )?;
        self.first_session_id.take();
        *self.save_next = false;
        Ok(())
    }

    pub(crate) fn copy_answer(&self, argument: &str, rich: bool) {
        if let Err(error) = tui::copy::run(
            &self.state.history.0,
            argument,
            &self.config.cwd,
            rich,
            Some(self.config_controls.settings()),
        ) {
            eprintln!(
                "Cannot copy response: {}",
                tui::safe_text(&error.to_string())
            );
        }
    }

    pub(crate) async fn side_question(
        &mut self,
        question: &str,
        rich: bool,
        terminal: &Terminal,
    ) -> io::Result<()> {
        let exchange = self
            .side_thread
            .main
            .ask(
                &self.runtime.agent,
                &self.state.history.0,
                self.state.journal.compaction(),
                question,
                rich,
                self.runtime.forks.enabled(),
            )
            .await?;
        if let Some(exchange) = exchange
            && let Err(error) =
                self.launch_fork_task("", terminal, approve_action_tui, Some(exchange))
        {
            eprintln!(
                "Cannot start conversation fork: {}",
                tui::safe_text(&error.to_string())
            );
        }
        Ok(())
    }

    pub(crate) fn rename(&mut self, name: &str) {
        let suggested;
        let name = if name.is_empty() {
            suggested =
                sessions::user_tasks(&self.state.history.0, self.state.journal.task_inputs());
            let Some(task) = suggested.first() else {
                eprintln!("Use /rename <name> or send a task first");
                return;
            };
            task.lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or(task)
        } else {
            name
        };
        match self.state.journal.rename(name) {
            Ok(()) => {
                let name = self.state.journal.name().unwrap();
                if let Some(peers) = &self.mcp.peers {
                    peers.rename(&name);
                }
                println!("Session name: {name}");
            }
            Err(error) => eprintln!("Cannot rename session: {error}"),
        }
    }

    pub(crate) fn color(&mut self, argument: &str) -> io::Result<()> {
        let report = tui::apply_color(&mut self.state.journal, argument)?;
        if *self.save_next
            && !self.state.journal.is_saved()
            && self.state.journal.context().color.is_some()
        {
            self.save_initial_managed()?;
        }
        println!("{report}");
        Ok(())
    }

    pub(crate) fn save(&mut self, path: &Path) {
        let previous = self.state.journal.is_saved();
        match self.state.save(path, self.config) {
            Ok(()) => {
                self.directories.set_transcript(path.to_owned());
                println!(
                    "Saved to {}. Later turns are logged there.",
                    tui::result_location(path, &self.config.cwd)
                );
                if previous {
                    println!("The previous session file keeps the history up to this point.");
                }
            }
            Err(error) => {
                let failure = save_failure(&self.config.cwd, path, &error);
                tui::eprint_wrapped(&failure);
            }
        }
    }

    pub(crate) fn export(&self, argument: &str, rich: bool) {
        let (messages, stop) = &self.state.history;
        if argument.is_empty()
            && messages.is_empty()
            && self.state.journal.context().peer_idle_notices.is_empty()
        {
            println!("{}", tui::export::empty_notice(argument));
            return;
        }
        match tui::export::run(&self.config.cwd, argument, rich, || {
            let status = sessions::state(messages, stop.as_ref(), self.state.report.is_some());
            sessions::transcript(
                self.config,
                messages,
                self.state.journal.task_inputs(),
                &self.state.journal.context().goal_evaluations,
                &self.state.journal.context().peer_idle_notices,
                &status,
                self.state.report.as_deref(),
            )
        }) {
            Ok(Some(report)) => println!("{report}"),
            Ok(None) => {}
            Err(error) => eprintln!(
                "Cannot write transcript: {}",
                tui::safe_text(&error.to_string())
            ),
        }
    }
}

fn save_failure(cwd: &Path, path: &Path, error: &io::Error) -> String {
    let shown = |path: &Path| {
        let relative = path
            .strip_prefix(cwd)
            .ok()
            .filter(|relative| !relative.as_os_str().is_empty());
        tui::safe_text(&relative.unwrap_or(path).display().to_string())
    };
    let reason = match error.kind() {
        io::ErrorKind::NotFound => match path.parent().filter(|parent| !parent.is_dir()) {
            Some(parent) => format!(
                "the folder {} does not exist. Create it, or choose another path.",
                shown(parent)
            ),
            None => tui::safe_text(&error.to_string()),
        },
        io::ErrorKind::AlreadyExists => {
            "a file already exists there. Choose a new file name.".to_owned()
        }
        io::ErrorKind::PermissionDenied => {
            "permission denied. Choose a folder you can write to.".to_owned()
        }
        _ => tui::safe_text(&error.to_string()),
    };
    format!("Cannot save to {}: {reason}", shown(path))
}

#[test]
fn save_failures_name_the_path_and_the_next_step() {
    let missing = Path::new("/nonexistent-noa/dir/s.jsonl");
    let elsewhere = Path::new("/work");
    assert_eq!(
        save_failure(
            elsewhere,
            missing,
            &io::Error::from(io::ErrorKind::NotFound)
        ),
        "Cannot save to /nonexistent-noa/dir/s.jsonl: the folder /nonexistent-noa/dir does not exist. Create it, or choose another path."
    );
    assert_eq!(
        save_failure(
            Path::new("/nonexistent-noa"),
            missing,
            &io::Error::from(io::ErrorKind::NotFound)
        ),
        "Cannot save to dir/s.jsonl: the folder dir does not exist. Create it, or choose another path."
    );
    assert!(
        save_failure(
            elsewhere,
            missing,
            &io::Error::from(io::ErrorKind::AlreadyExists)
        )
        .ends_with("a file already exists there. Choose a new file name.")
    );
    assert!(
        save_failure(elsewhere, missing, &io::Error::other("disk full\x1b[31m"))
            .ends_with(": disk full[31m")
    );
}
