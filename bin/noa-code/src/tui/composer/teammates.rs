use super::Composer;
use crate::background_tasks;
use crate::tui::commands::{COMMANDS, split_command};
use crate::tui::menu::{MenuAction, MenuBindings, read_menu, select_menu_item_in};
use crate::tui::task::Task;
use crate::tui::text::safe_text;
use crate::tui::{copy, transcript};
use noa_code_core::Block;
use noa_code_tools::SkillContent;
use std::io;

impl Composer {
    pub(crate) fn viewing_teammate(&self) -> bool {
        self.teammate.is_some()
    }

    pub(crate) fn can_suggest_prompt(&self) -> bool {
        !self.viewing_teammate()
            && self.editor.text().is_empty()
            && !self.editor.has_images()
            && self.editor.history_search.is_none()
            && self.editor.vim_typing()
            && self.pending_inputs.lock().drafts.is_empty()
    }

    pub(in crate::tui) fn selected_teammate_transcript(&self) -> Option<&transcript::Live> {
        self.teammate
            .as_ref()
            .and_then(background_tasks::Job::teammate_transcript)
    }

    pub(crate) fn teammate_transcript(&self) -> Option<transcript::Live> {
        self.selected_teammate_transcript()
            .cloned()
            .map(|transcript| {
                transcript
                    .with_max_prose_width(self.renderer.max_prose_width())
                    .with_time_format(self.renderer.time_format())
            })
    }

    pub(in crate::tui) fn teammate_editor_reference(&self) -> Option<String> {
        let transcript = self.teammate_transcript()?;
        copy::response(&transcript.side_context().snapshot(), 0)
    }

    pub(super) fn select_teammate(&mut self) -> io::Result<()> {
        loop {
            let teammates = self.background.teammates();
            if teammates.is_empty() && self.teammate.is_none() {
                println!("No active teammates.");
                return Ok(());
            }
            let labels: Vec<_> = teammates
                .iter()
                .map(|job| format!("{} · {}", job.teammate_name(), job.teammate_status()))
                .collect();
            let options: Vec<_> = std::iter::once(("Lead", false))
                .chain(labels.iter().map(|label| (label.as_str(), false)))
                .collect();
            let selected = self
                .teammate
                .as_ref()
                .and_then(|focused| {
                    teammates
                        .iter()
                        .position(|job| job.id == focused.id)
                        .map(|index| index + 1)
                })
                .unwrap_or(0);
            match read_menu(
                (
                    "Team conversations\nUp/Down select · Enter open · x stop · Esc back",
                    None,
                ),
                &options,
                false,
                selected,
                true,
                MenuBindings::Select,
            )? {
                Some(MenuAction::Select(index, _)) => {
                    self.teammate = index
                        .checked_sub(1)
                        .and_then(|index| teammates.get(index).cloned());
                    return Ok(());
                }
                Some(MenuAction::Stop(index)) => {
                    if let Err(error) = self.background.stop(&teammates[index - 1].id) {
                        eprintln!("{}", safe_text(&error));
                    }
                }
                None => return Ok(()),
            }
        }
    }

    pub(in crate::tui) fn send_teammate_prompt(&mut self, text: String) {
        let teammate = self.teammate.as_ref().expect("selected teammate");
        let result = self.deliver_teammate_prompt(teammate, &text);
        let editor = self
            .teammate_editors
            .entry(teammate.id.clone())
            .or_default();
        match result {
            Ok(prompt) => editor.remember(prompt),
            Err(error) => {
                editor.replace_text(&text);
                eprintln!("{}", safe_text(&error));
            }
        }
    }

    fn deliver_teammate_prompt(
        &self,
        teammate: &background_tasks::Job,
        text: &str,
    ) -> Result<String, String> {
        let mut task = Task::new(text.to_owned());
        task.apply_project_skill(&self.skills)
            .map_err(|error| error.to_string())?;
        let mut blocks = task.prompt(None);
        if task.forked_skill.is_some()
            || task
                .skills
                .iter()
                .any(|skill| matches!(skill.content, SkillContent::Shell(_)))
        {
            blocks.push(Block::ModelContext(
                "The user invoked a skill. Use the Skill tool in this session to run it.".into(),
            ));
        }
        teammate.send_user_prompt(text, blocks)?;
        Ok(task.text)
    }

    pub(in crate::tui) fn send_addressed_teammate_prompt(&mut self, draft: &str) -> bool {
        if self.viewing_teammate() {
            return false;
        }
        let Some(address) = draft.trim_start().strip_prefix('@') else {
            return false;
        };
        let (name, message) = address
            .split_once(char::is_whitespace)
            .unwrap_or((address, ""));
        let result = match self.background.addressed_teammate(name) {
            Ok(None) => return false,
            Ok(Some(_)) if message.trim().is_empty() => {
                Err("Enter a message after the name.".into())
            }
            Ok(Some(teammate)) => self.deliver_teammate_prompt(&teammate, message),
            Err(error) => Err(error.into()),
        };
        match result {
            Ok(_) => {
                self.editor.remember(draft.to_owned());
                println!("Message sent to @{}.", safe_text(name));
            }
            Err(error) => {
                self.restore_draft(draft);
                eprintln!("@{} · {}", safe_text(name), safe_text(&error));
            }
        }
        true
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::tui) enum TeammateInput {
    Prompt,
    Lead,
    ConfirmLead,
    LeadModel,
}

pub(in crate::tui) fn teammate_input(text: &str) -> TeammateInput {
    match split_command(text).0 {
        "/model" | "/fast" => TeammateInput::LeadModel,
        "/compact" | "/clear" | "/reset" | "/new" | "/rewind" | "/undo" | "/checkpoint" => {
            TeammateInput::ConfirmLead
        }
        command if COMMANDS.contains(&command) || crate::plugins::slash_command(text).is_some() => {
            TeammateInput::Lead
        }
        _ => TeammateInput::Prompt,
    }
}

pub(super) fn confirm_lead_command(command: &str) -> io::Result<bool> {
    Ok(select_menu_item_in(
        (&format!("Run {command} on the lead conversation?"), None),
        &[("Cancel", false), ("Run on lead", false)],
        false,
        0,
        MenuBindings::Confirmation,
    )?
    .is_some_and(|(index, _)| index == 1))
}
