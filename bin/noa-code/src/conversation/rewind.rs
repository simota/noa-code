use std::io::{self, IsTerminal};

use noa_code_noa::AgentState;

use crate::approval_dialog::{approve_action, approve_action_tui};
use crate::conversation::Conversation;
use crate::runtime::{Compaction, Terminal, TurnInterrupt};
use crate::{managed_sessions, tui};

impl Conversation<'_, '_> {
    pub(crate) async fn rewind(
        &mut self,
        argument: &str,
        composer: Option<&mut tui::Composer>,
        terminal: &mut Terminal,
    ) -> io::Result<()> {
        #[derive(Clone, Copy)]
        enum Action {
            Conversation,
            Code,
            Both,
            SummarizeFrom,
            SummarizeUpTo,
        }

        if argument == "previous" || (argument == "0" && self.previous.is_some()) {
            if let Err(error) = self.resume_previous(composer, terminal).await {
                eprintln!(
                    "Cannot resume previous session: {}",
                    tui::safe_text(&error.to_string())
                );
            }
            return Ok(());
        }
        let previous_label = self.previous.as_ref().map(|previous| {
            let identifier = managed_sessions::id_from_transcript(&previous.path)
                .unwrap_or_else(|| previous.path.to_string_lossy().into_owned());
            format!("/resume {identifier} (previous session)")
        });
        let mut prompts = self.state.rewind_prompts();
        prompts.reverse();
        if prompts.is_empty() && previous_label.is_none() {
            println!("No prompts to rewind.");
            return Ok(());
        }
        if prompts.is_empty() && !argument.is_empty() {
            println!("Use /rewind previous to resume the previous session.");
            return Ok(());
        }
        let captions: Vec<_> = prompts
            .iter()
            .map(|(_, prompt, _)| {
                prompt
                    .lines()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or("[Image attachment]")
                    .to_owned()
            })
            .collect();
        let files_at = |index: usize| {
            let store = self.runtime.checkpoints.as_ref()?;
            let id = prompts[index].2.as_deref()?;
            let timeline = self
                .state
                .journal
                .context()
                .file_checkpoints
                .iter()
                .map(|entry| entry.backup.clone())
                .collect::<Vec<_>>();
            if !timeline.iter().any(|backup| backup == id) {
                return None;
            }
            match store.changes_since(id, &timeline) {
                Ok(plan) => (!plan.is_empty()).then_some(plan),
                Err(error) => {
                    eprintln!(
                        "Cannot inspect file checkpoint: {}",
                        tui::safe_text(&error.to_string())
                    );
                    None
                }
            }
        };
        let (index, action, files, focus) = if !argument.is_empty() {
            let (number, rest) = tui::split_command(argument);
            let Some(index) = number
                .parse::<usize>()
                .ok()
                .and_then(|number| number.checked_sub(1))
                .filter(|&index| index < prompts.len())
            else {
                println!("Choose a prompt number from 1 to {}.", prompts.len());
                return Ok(());
            };
            let (verb, focus) = tui::split_command(rest);
            let action = match (verb, focus) {
                ("", "") => Action::Conversation,
                ("code", "") => Action::Code,
                ("both", "") => Action::Both,
                ("from", _) => Action::SummarizeFrom,
                ("up", _) => Action::SummarizeUpTo,
                _ => {
                    println!("Use /rewind <number> [code|both|from [focus]|up [focus]].");
                    return Ok(());
                }
            };
            let files = if matches!(action, Action::Code | Action::Both) {
                let Some(files) = files_at(index) else {
                    println!("No tracked file changes to restore for that prompt.");
                    return Ok(());
                };
                Some(files)
            } else {
                None
            };
            (index, action, files, focus.to_owned())
        } else if composer.is_some() || tui::screen_reader::enabled() {
            let labels = previous_label
                .as_deref()
                .into_iter()
                .chain(captions.iter().map(String::as_str))
                .map(|label| (label, false))
                .collect::<Vec<_>>();
            loop {
                let Some((index, _)) = tui::select_menu_item(
                    "Rewind · Choose a prompt · Esc cancels",
                    &labels,
                    false,
                )?
                else {
                    return Ok(());
                };
                let Some(index) = index.checked_sub(usize::from(previous_label.is_some())) else {
                    if let Err(error) = self.resume_previous(composer, terminal).await {
                        eprintln!(
                            "Cannot resume previous session: {}",
                            tui::safe_text(&error.to_string())
                        );
                    }
                    return Ok(());
                };
                let files = files_at(index);
                let before = prompts[index].0;
                let messages = &self.state.history.0;
                let mut actions = Vec::new();
                if files.is_some() {
                    actions.push(("Restore code and conversation", Some(Action::Both), false));
                }
                actions.push(("Restore conversation", Some(Action::Conversation), false));
                if files.is_some() {
                    actions.push(("Restore code", Some(Action::Code), false));
                }
                for (label, action, range) in [
                    (
                        "Summarize from here",
                        Action::SummarizeFrom,
                        before..messages.len(),
                    ),
                    ("Summarize up to here", Action::SummarizeUpTo, 0..before),
                ] {
                    if !self.model_controls.settings.compaction_disabled()
                        && self
                            .state
                            .journal
                            .validate_partial_compaction(messages, &range)
                            .is_ok()
                    {
                        actions.push((label, Some(action), true));
                    }
                }
                actions.push(("Never mind", None, false));
                let labels = actions
                    .iter()
                    .map(|(label, _, focus)| (*label, *focus))
                    .collect::<Vec<_>>();
                if let Some((choice, focus)) = tui::select_menu_item(
                    "Rewind · Choose an action · Esc goes back",
                    &labels,
                    true,
                )? && let Some(action) = actions[choice].1
                {
                    break (index, action, files, focus);
                }
            }
        } else {
            if let Some(label) = previous_label {
                println!("0. {} · /rewind previous", tui::safe_text(&label));
            }
            for (index, caption) in captions.iter().enumerate() {
                println!(
                    "{}. {}",
                    index + 1,
                    tui::clip_with_ellipsis(&tui::safe_text(caption), 100)
                );
            }
            if !prompts.is_empty() {
                println!("Use /rewind <number> [code|both|from [focus]|up [focus]].");
            }
            return Ok(());
        };
        let (before, prompt, _) = &prompts[index];
        if matches!(action, Action::SummarizeFrom | Action::SummarizeUpTo) {
            let from = matches!(action, Action::SummarizeFrom);
            let range = if from {
                *before..self.state.history.0.len()
            } else {
                0..*before
            };
            return self
                .summarize_rewind(
                    range,
                    &focus,
                    from.then_some(prompt.as_str()),
                    composer,
                    terminal,
                )
                .await;
        }
        if !matches!(action, Action::Code)
            && let Err(error) = self
                .state
                .journal
                .rewind_prompt(&self.state.history.0, *before)
        {
            eprintln!("Cannot rewind conversation: {error}");
            return Ok(());
        }
        if !matches!(action, Action::Conversation) {
            self.background.cancel_and_wait().await;
            let store = self
                .runtime
                .checkpoints
                .as_ref()
                .expect("checkpoint store for restore");
            let files = files.expect("selected file restore has a plan");
            match store.restore(files) {
                Ok(report) => println!(
                    "Restored {} files. Skipped {}.",
                    report.files, report.skipped
                ),
                Err(error) => {
                    eprintln!(
                        "Cannot restore code: {}",
                        tui::safe_text(&error.to_string())
                    );
                    return Ok(());
                }
            }
            if matches!(action, Action::Code) {
                return Ok(());
            }
        }
        if let Err(error) = self.state.rewind(*before) {
            eprintln!("Cannot rewind conversation: {error}");
            return Ok(());
        }
        *self.handoff = None;
        *self.findings = None;
        if let Err(error) = self
            .runtime
            .permissions
            .reset_plan(self.state.journal.context().approved_plan.as_deref())
        {
            eprintln!("Cannot reset the plan draft: {error}");
        }
        self.side_thread.clear();
        self.background.reset().await;
        self.background
            .checklist()
            .restore(self.state.journal.context().task_list.clone());
        self.background
            .checklist()
            .restore_expanded(self.state.journal.context().task_list_expanded);
        self.subagent_followups.clear();
        terminal.reset_conversation();
        terminal.restore_advisor_pairing(self.state.journal.context());
        terminal.restore_file_reads(self.state.journal.context())?;
        println!("Conversation restored.");
        if let Some(composer) = composer {
            composer.restore_draft(prompt);
        } else if !prompt.is_empty() {
            println!("{}", tui::safe_text(prompt));
        }
        Ok(())
    }

    async fn summarize_rewind(
        &mut self,
        range: std::ops::Range<usize>,
        focus: &str,
        draft: Option<&str>,
        mut composer: Option<&mut tui::Composer>,
        terminal: &mut Terminal,
    ) -> io::Result<()> {
        if self.model_controls.settings.compaction_disabled() {
            println!("Summarizing conversation is disabled by DISABLE_COMPACT.");
            return Ok(());
        }
        if let Err(error) = self
            .state
            .journal
            .validate_partial_compaction(&self.state.history.0, &range)
        {
            eprintln!("Cannot summarize conversation: {error}");
            return Ok(());
        }
        let interrupt = io::stdin()
            .is_terminal()
            .then(TurnInterrupt::start)
            .transpose()?;
        let approve = if composer.is_some() {
            approve_action_tui
        } else {
            approve_action
        };
        let transcript = composer
            .as_ref()
            .map(|composer| composer.live_transcript(self.state, None));
        terminal.working_status = composer.as_deref_mut().and_then(|composer| {
            composer.prepare_working_status(self.state, terminal.latest_usage())
        });
        let work = self.runtime.summarize_conversation(
            &self.state.history,
            &mut self.state.journal,
            range.clone(),
            focus,
            terminal,
        );
        let work = self.background.serve(
            approve,
            io::stdin().is_terminal() && io::stderr().is_terminal(),
            true,
            work,
        );
        let result = tui::while_working(composer.as_deref_mut(), transcript.as_ref(), work).await;
        terminal.working_status = None;
        drop(interrupt);
        terminal.reporter.report(AgentState::Idle);
        match result? {
            Ok(Compaction::Summary(summary)) => {
                if let Err(error) = self.state.summarize(range, summary) {
                    eprintln!("Cannot save conversation summary: {error}");
                    return Ok(());
                }
                self.api.advisor_availability.reset_pairing();
                terminal.clear_context_usage();
                self.side_thread.clear();
                self.context_files.reload_skills();
                terminal.reload_compacted_instructions(
                    self.directories,
                    self.context_files,
                    Some(&mut self.state.journal),
                );
                println!("{}", noa_code_agent::PARTIALLY_COMPACTED_REPORT);
                if let Some(composer) = composer {
                    composer.restore_draft(draft.unwrap_or_default());
                } else if let Some(prompt) = draft.filter(|prompt| !prompt.is_empty()) {
                    println!("{}", tui::safe_text(prompt));
                }
            }
            Ok(Compaction::Empty) => println!("No messages to summarize."),
            Ok(Compaction::Interrupted) => println!("Compaction interrupted."),
            Ok(Compaction::Blocked(report)) => println!("{report}"),
            Err(error) => eprintln!(
                "Cannot summarize conversation: {}",
                tui::safe_text(&error.to_string())
            ),
        }
        Ok(())
    }
}
