use super::{Composer, Input};
use crate::tui::commands::{
    COMMANDS, add_dir_command, cd_command, chat_command_available, color_command, compact_command,
    context_command, copy_command, reload_plugins_command, reload_skills_command, side_question,
    skills_report, split_command,
};
use crate::tui::editor::QueuedDraft;
use crate::tui::menu::select_menu_item_at;
use crate::tui::report_panel::ReportPanel;
use crate::tui::task::Task;
use crate::tui::text::safe_text;
use crate::tui::{
    CONTEXT_FULL_RESTART_HINT, agent_view, hook_browser, issue_links, keybindings, memory,
    prompt_size, screen_reader, terminal_setup, theme, transcript,
};
use crate::wall_clock::TimeFormat;
use crate::{background_tasks, model_controls, permission_controls, recap, sessions};
use std::io::{self, IsTerminal};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

impl Composer {
    pub(super) fn hold_for_handoff(&mut self, draft: QueuedDraft) {
        self.handoff_draft = Some(draft);
        println!(
            "{}",
            if self.slash_commands {
                "Draft held in memory. Use /handoff [path] to edit and send it in a fresh context."
            } else {
                CONTEXT_FULL_RESTART_HINT
            }
        );
    }

    pub(super) fn run_view_command(
        &mut self,
        input: &str,
        state: &sessions::ConversationState,
        time_format: &TimeFormat,
        renderer_notice: &mut Option<String>,
    ) -> io::Result<bool> {
        if self.slash_commands
            && let ("/scroll-speed", argument) = split_command(input)
        {
            let fullscreen =
                self.teammate.is_none() && (self.renderer.fullscreen() || self.focused());
            match transcript::View::scroll_speed(
                &self.renderer.wheel,
                fullscreen,
                self.verbose_output.enabled(),
                argument,
            ) {
                Ok(view) => transcript::Transcript::from_state(state)
                    .with_pr_url_template(self.pr_url_template.clone())
                    .with_max_prose_width(self.renderer.max_prose_width())
                    .with_time_format(time_format.clone())
                    .open_view(view)?,
                Err(notice) if fullscreen => *renderer_notice = Some(notice.to_owned()),
                Err(notice) => println!("{notice}"),
            }
            return Ok(true);
        }
        if self.slash_commands
            && let ("/tui", argument) = split_command(input)
        {
            let focused = self.focused();
            let notice = self.renderer.command(argument, focused);
            if self.teammate.is_none() && (self.renderer.fullscreen() || focused) {
                *renderer_notice = Some(notice);
            } else {
                println!("{notice}");
            }
            return Ok(true);
        }
        if self.slash_commands && input == "/focus" {
            if !self.renderer.focus_available() {
                println!("/focus requires an interactive fullscreen terminal.");
                return Ok(true);
            }
            if let Err(error) = self.focus_view.toggle() {
                eprintln!("Cannot save focus preference: {error}");
            }
            if !self.focus_view.enabled() {
                println!("Focus view off.");
            }
            return Ok(true);
        }
        if self.slash_commands && keybindings::command(input) {
            keybindings::open_config();
            return Ok(true);
        }
        if self.slash_commands && terminal_setup::command(input) {
            terminal_setup::run();
            return Ok(true);
        }
        if self.slash_commands && hook_browser::command(input) {
            hook_browser::open(&self.directories, true)?;
            return Ok(true);
        }
        if self.slash_commands && memory::command(input) {
            memory::run(
                &self.directories,
                &self.skills.explicit_workspace_directories(),
                true,
            );
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn run_builtin_command(
        &mut self,
        task: String,
        context_full: bool,
        ide_selection: crate::ide::PromptSelection,
        queued_diff: Option<Option<crate::review::PromptDiff>>,
    ) -> io::Result<ControlFlow<Option<Input>>> {
        let input = task.trim();
        let (command, arguments) = input.split_once(' ').unwrap_or((input, ""));
        let arguments = arguments.trim();
        match (command, arguments) {
            ("/exit" | "/quit", "") => return Ok(ControlFlow::Break(None)),
            ("/help", topic) => {
                if let Some(command) = transcript::Transcript::open_help(
                    topic,
                    &self.skills,
                    &self.mcp,
                    self.advisor_enabled,
                )? {
                    self.restore_draft(&format!("{command} "));
                }
            }
            ("/status", "") => return Ok(ControlFlow::Break(Some(Input::Task(Task::new(task))))),
            ("/heapdump", "") => match std::env::home_dir()
                .ok_or_else(|| io::Error::other("no home directory"))
                .and_then(|home| {
                    crate::heapdump::write(&home, crate::wall_clock::unix_millis().unwrap_or(0))
                }) {
                Ok(path) => println!(
                    "Wrote memory diagnostics to {}. Attach this file when reporting a memory issue.",
                    safe_text(&path.to_string_lossy())
                ),
                Err(error) => println!(
                    "Cannot write memory diagnostics: {}",
                    safe_text(&error.to_string())
                ),
            },
            ("/release-notes", version) => self.show_release_notes(version)?,
            ("/restart" | "/update", "") => {
                if self
                    .directories
                    .transcript()
                    .is_some_and(|path| path.is_file())
                {
                    crate::restart::request();
                    return Ok(ControlFlow::Break(None));
                }
                println!("This session is not saved yet, so a restart could not resume it.");
            }
            ("/sessions", directory) => {
                self.list_sessions(&self.cwd.join(directory));
            }
            ("/rename", name) => {
                return Ok(ControlFlow::Break(Some(Input::Rename(name.to_owned()))));
            }
            ("/list-agents" | "/peers", query) => {
                return Ok(ControlFlow::Break(Some(Input::Peers(query.to_owned()))));
            }
            ("/resume" | "/continue", "") => {
                return Ok(ControlFlow::Break(Some(Input::Resume(None))));
            }
            ("/resume" | "/continue", choice) => {
                let path = if let Ok(number) = choice.parse::<usize>() {
                    let Some(path) = number
                        .checked_sub(1)
                        .and_then(|index| self.session_choices.get(index))
                    else {
                        println!("Choose a session number from /sessions");
                        return Ok(ControlFlow::Continue(()));
                    };
                    path.clone()
                } else {
                    PathBuf::from(choice)
                };
                return Ok(ControlFlow::Break(Some(Input::Resume(Some(path)))));
            }
            ("/save", "") => println!("Use {command} <path>"),
            ("/save", path) => {
                return Ok(ControlFlow::Break(Some(Input::Save(self.cwd.join(path)))));
            }
            ("/export", path) => {
                return Ok(ControlFlow::Break(Some(Input::Export(path.to_owned()))));
            }
            ("/diff", "") => match self.toggle_diff_panel() {
                Ok(true) => (),
                Ok(false) => self.open_diff_dialog()?,
                Err(notice) => println!("{notice}"),
            },
            ("/review", "") => return Ok(ControlFlow::Break(Some(Input::Review))),
            ("/security-review", "") => return Ok(ControlFlow::Break(Some(Input::SecurityReview))),
            ("/handoff", path) => {
                let path = (!path.is_empty()).then(|| self.cwd.join(path));
                return Ok(ControlFlow::Break(Some(Input::Handoff(path))));
            }
            ("/skills", "") => {
                let report = skills_report(&self.skills, &self.mcp, self.selected_skill.as_deref());
                if self.fullscreen()
                    && io::stdout().is_terminal()
                    && report.lines().count()
                        > usize::from(agent_view::dimensions().1.saturating_sub(2))
                {
                    let mut panel = ReportPanel::open_list(&self.renderer.wheel)?;
                    let report = format!("Skills\n{report}");
                    while panel
                        .read_key(&report, "↑↓ scroll · PgUp/PgDn page · Esc closes")?
                        .is_some()
                    {}
                } else {
                    super::super::print_report(Some("Skills"), &report)?;
                }
            }
            ("/skill", "") => {
                println!("Use /skills to list skills or /skill <name> to select one.")
            }
            ("/skill", name) => {
                if name == "-" {
                    self.selected_skill = None;
                    println!("Skill selection cleared");
                } else if self.skills.user_skill(name) {
                    self.selected_skill = Some(name.to_owned());
                    println!("Skill for the next prompt  {name}");
                } else {
                    println!("Unknown skill  {}", safe_text(name));
                }
            }
            ("", "") => {}
            _ if context_full => {
                self.editor.remember(task.clone());
                self.hold_for_handoff(QueuedDraft::plain(task));
            }
            _ if self.hold_misspelled_command(input) => {}
            _ => {
                if let Some(Input::Task(mut prepared)) = self.prepare_task(task) {
                    prepared.set_ide_selection(ide_selection);
                    prepared.prompt_diff = queued_diff
                        .unwrap_or_else(|| self.take_prompt_diff(&prepared.text))
                        .map(Box::new);
                    return Ok(ControlFlow::Break(Some(Input::Task(prepared))));
                }
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn hold_misspelled_command(&mut self, input: &str) -> bool {
        if self.held_command.take().as_deref() == Some(input)
            || !self.slash_commands
            || chat_command_available(input, &self.skills, Some(&self.mcp))
        {
            return false;
        }
        let skills = self.skill_completions();
        let Some(command) = closest_command(input, &skills) else {
            return false;
        };
        println!(
            "Unknown command. Did you mean {command}? Press Enter again to send it as a prompt."
        );
        self.editor.replace_text(input);
        self.held_command = Some(input.to_owned());
        true
    }

    pub(super) fn open_transcript(
        &self,
        state: &sessions::ConversationState,
        time_format: &TimeFormat,
    ) -> io::Result<Option<Input>> {
        let view = self.transcript_view();
        if let Some(transcript) = self.teammate_transcript() {
            if self.slash_commands {
                return Ok(Some(Input::TeammateTranscript));
            }
            transcript.open_snapshot(view)?;
        } else {
            transcript::Transcript::from_state(state)
                .with_issue_host(issue_links::Host::for_directory(&self.cwd))
                .with_pr_url_template(self.pr_url_template.clone())
                .with_max_prose_width(self.renderer.max_prose_width())
                .with_time_format(time_format.clone())
                .open_view(
                    view.with_link_workspace(
                        &self.cwd,
                        self.permission_controls
                            .as_ref()
                            .map(permission_controls::Controls::rules),
                        &self.launch_roots,
                    ),
                )?;
        }
        Ok(None)
    }

    pub(super) fn cycle_permissions(&self) {
        if let Some(teammate) = &self.teammate {
            match teammate.cycle_teammate_permission_mode() {
                Ok(mode) => println!(
                    "{} · next turn {}",
                    safe_text(teammate.teammate_name()),
                    mode.name()
                ),
                Err(error) => eprintln!("{error}"),
            }
            return;
        }
        if let Some(controls) = &self.permission_controls {
            permission_controls::display_mode_change(controls.cycle());
        }
    }

    fn show_release_notes(&self, version: &str) -> io::Result<()> {
        let releases = crate::release_notes::releases();
        let picker = version.is_empty() && io::stdout().is_terminal() && !screen_reader::enabled();
        let version = if picker {
            let mut options: Vec<(&str, bool)> = vec![("Show all versions", false)];
            options.extend(releases.iter().map(|release| (release.version, false)));
            match select_menu_item_at("Release notes", &options, false, 0)? {
                None => return Ok(()),
                Some((0, _)) => None,
                Some((index, _)) => Some(releases[index - 1].version),
            }
        } else {
            Some(version).filter(|version| !version.is_empty())
        };
        match crate::release_notes::render(&releases, version) {
            Some(notes) => println!("{notes}"),
            None => println!(
                "No release notes for {}.",
                safe_text(version.unwrap_or_default())
            ),
        }
        Ok(())
    }

    fn list_sessions(&mut self, directory: &Path) {
        self.session_choices.clear();
        let entries = match sessions::catalog(directory) {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!("Cannot list sessions: {error}");
                return;
            }
        };
        if entries.is_empty() {
            let _ = super::super::print_report(
                None,
                &format!(
                    "No saved JSONL sessions in {}. /sessions lists files saved with /save; use /resume to choose a recorded conversation.",
                    safe_text(&directory.display().to_string())
                ),
            );
        }
        let width = usize::from(prompt_size().0);
        let now = std::time::SystemTime::now();
        for entry in entries {
            let name = entry.path.file_name().unwrap_or_default().to_string_lossy();
            let number = self.session_choices.len() + 1;
            println!("{}", sessions::describe(number, &name, &entry, now, width));
            self.session_choices.push(entry.path);
        }
    }
}

fn closest_command<'a>(input: &str, skills: &'a [String]) -> Option<&'a str> {
    if input.len() < 4 || !input.starts_with('/') || input.contains(char::is_whitespace) {
        return None;
    }
    COMMANDS
        .iter()
        .copied()
        .chain(skills.iter().map(String::as_str))
        .find(|command| crate::cli::within_one_command_edit(input.as_bytes(), command.as_bytes()))
}

#[test]
fn only_a_single_misspelled_command_is_held_for_confirmation() {
    let skills = ["/deploy".to_owned()];
    assert_eq!(closest_command("/stauts", &skills), Some("/status"));
    assert_eq!(closest_command("/deplo", &skills), Some("/deploy"));
    for prompt in ["/usr/bin", "/status now", "status", "/x", "/unknown"] {
        assert_eq!(closest_command(prompt, &skills), None, "{prompt}");
    }
}

pub(super) fn runs_as_task(input: &str, plugin_command: bool) -> bool {
    compact_command(input).is_some()
        || context_command(input).is_some()
        || crate::doctor::command(input)
        || crate::doctor::skill_command(input)
        || crate::usage_view::command(input).is_some()
        || side_question(input).is_some()
        || recap::command(input)
        || crate::goal::command(input).is_some()
        || copy_command(input).is_some()
        || color_command(input).is_some()
        || theme::command(input).is_some()
        || add_dir_command(input).is_some()
        || cd_command(input).is_some()
        || reload_skills_command(input).is_some()
        || plugin_command
        || reload_plugins_command(input).is_some()
        || model_controls::Command::parse(input).is_some()
        || permission_controls::Command::parse(input).is_some()
        || background_tasks::Command::parse(input).is_some()
        || crate::workflows::runtime::Command::parse(input).is_some()
        || matches!(
            split_command(input).0,
            "/deep-research" | "/workflow-authoring"
        )
        || crate::scheduled_tasks::command(input).is_some()
        || crate::config_controls::command(input).is_some()
        || matches!(
            split_command(input).0,
            "/bg" | "/background" | "/fork" | "/subtask"
        )
        || crate::mcp::SlashCommand::parse(input).is_some()
        || crate::ide::command(input)
}
