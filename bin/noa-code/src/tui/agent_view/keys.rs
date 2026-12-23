use super::*;

impl View {
    pub(super) fn rename_key(&mut self, key: KeyEvent, control: bool, plain: bool) {
        let Some(rename) = &mut self.rename else {
            return;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('c') if key.code == KeyCode::Esc || control => {
                self.rename = None;
                self.message.clear();
            }
            KeyCode::Enter => {
                let name: String = rename.input.text().iter().collect();
                match jobs::rename(&rename.id, &name) {
                    Ok(()) => {
                        self.rename = None;
                        self.message = "Session renamed.".into();
                    }
                    Err(error) => self.message = error.to_string(),
                }
            }
            KeyCode::Backspace => rename.input.backspace(),
            KeyCode::Delete => rename.input.delete(),
            KeyCode::Left => rename.input.left(),
            KeyCode::Right => rename.input.right(),
            KeyCode::Home => rename.input.home(),
            KeyCode::End => rename.input.end(),
            KeyCode::Char('u') if control => rename.input.clear(),
            KeyCode::Char(character) if plain => rename.input.insert(&character.to_string()),
            _ => (),
        }
    }

    pub(super) fn apply_shortcut(
        &mut self,
        shortcut: Shortcut,
        key: KeyEvent,
        lines: &[Line<'_>],
        selected: Option<usize>,
        row: Option<&Row>,
    ) {
        match shortcut {
            Shortcut::PreviousGroup | Shortcut::NextGroup => {
                let is_header = |index| matches!(lines[index], Line::Header(_));
                let next = if shortcut == Shortcut::PreviousGroup {
                    (0..selected.unwrap_or(lines.len()))
                        .rev()
                        .find(|&index| is_header(index))
                } else {
                    (selected.map_or(0, |index| index + 1)..lines.len())
                        .find(|&index| is_header(index))
                };
                if let Some(index) = next {
                    self.select(Some(lines[index]));
                    self.message.clear();
                }
            }
            Shortcut::SwitchView => {
                let directories = !self.directories;
                match jobs::save_grouping(directories) {
                    Ok(()) => {
                        self.directories = directories;
                        self.message.clear();
                    }
                    Err(error) => self.message = error.to_string(),
                }
            }
            Shortcut::TogglePin => {
                if let Some(row) = row {
                    self.message = status_message(jobs::toggle_pin(row.id()), "");
                }
            }
            Shortcut::Find => {
                if !self.peek {
                    self.draft.replace_text("n:");
                }
            }
            Shortcut::Rename => {
                if let Some(row) = row {
                    let mut input = Editor::default();
                    input.replace_text(row.field("name"));
                    self.rename = Some(Rename {
                        id: row.id().to_owned(),
                        input,
                    });
                    self.message.clear();
                }
            }
            Shortcut::ExternalEditor => unreachable!("the external editor suspends the screen"),
            Shortcut::Undo => self.draft.undo(),
            Shortcut::PasteImage => {
                if key.kind == KeyEventKind::Press {
                    self.message =
                        if self.peek && row.is_some_and(|row| row.field("kind") == "shell") {
                            "Shell jobs accept text input only.".into()
                        } else {
                            self.draft.paste_image().unwrap_or_default()
                        };
                }
            }
        }
    }

    pub(super) fn prepare_removal(
        &mut self,
        focus: Option<Line<'_>>,
        rows: &[Row],
        scope: Option<&Path>,
        filters: &Filters<'_>,
    ) {
        if let Some(Line::Header(group)) = focus {
            self.message =
                remove_group(group, rows, scope, filters).unwrap_or_else(|error| error.to_string());
        } else if let Some(row) = focus.and_then(Line::row) {
            match jobs::RemovalTarget::prepare(&row.data) {
                Ok(mut target) => {
                    let result = target.stop();
                    let stopped = result.is_ok();
                    if stopped && !self.directories {
                        self.collapsed.remove(&Group::Completed);
                    }
                    self.message = status_message(result, "");
                    self.removal = Some(RemovalConfirmation {
                        target,
                        deadline: Instant::now() + Duration::from_secs(2),
                        stopped,
                    });
                }
                Err(error) => self.message = error.to_string(),
            }
        }
    }

    pub(super) fn paste(&mut self, text: &str, row: Option<&Row>) {
        self.draft.exit_confirmation.reset();
        self.removal = None;
        if self.restart.take().is_some() {
            self.message.clear();
        }
        self.show_shortcuts = false;
        self.clear_deadline = None;
        if let Some(rename) = &mut self.rename {
            rename.input.insert(&text.replace(['\r', '\n'], " "));
        } else if self.peek && row.is_some_and(|row| row.field("kind") == "shell") {
            self.draft.insert_paste(text);
        } else {
            self.draft.insert_agent_paste(text);
        }
    }

    pub(super) fn help_key(
        &mut self,
        chord: &mut ChatChord,
        keybindings: &Keybindings,
        key: KeyEvent,
    ) -> bool {
        let action = chord.accept(keybindings, key, Instant::now(), KeyContext::Help);
        if self.message == WAITING_FOR_KEY {
            self.message.clear();
        }
        match action {
            ChatKey::Waiting => {
                self.message = WAITING_FOR_KEY.into();
                return true;
            }
            ChatKey::Canceled => return true,
            ChatKey::DismissHelp => {
                self.show_shortcuts = false;
                return true;
            }
            _ => {}
        }
        if key.code == KeyCode::Char('?')
            && key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
        {
            self.show_shortcuts = false;
            return true;
        }
        false
    }

    pub(super) fn removal_key(
        &mut self,
        key: KeyEvent,
        remove_key: bool,
        return_to: &mut Option<&str>,
    ) -> bool {
        let Some(pending) = self.removal.take() else {
            return false;
        };
        if key.code == KeyCode::Esc {
            self.message = "Removal canceled.".into();
            return true;
        }
        if remove_key && Instant::now() < pending.deadline {
            let target = pending.target;
            let result = target.remove();
            if result.is_ok() && *return_to == Some(target.id()) {
                *return_to = None;
            }
            self.message = status_message(
                result,
                &format!("Removed background session {}", target.short_id()),
            );
            return true;
        }
        false
    }

    pub(super) fn suggestion_key(
        &mut self,
        chord: &mut ChatChord,
        keybindings: &Keybindings,
        key: KeyEvent,
    ) -> bool {
        if let Some(list) = self.suggestions.as_mut().filter(|list| list.active())
            && (self.draft.vim_mode().is_none()
                || !self.draft.vim_typing()
                || key.code != KeyCode::Esc
                || !key.modifiers.is_empty()
                || keybindings.completion_handles_escape(key, Some(AutocompleteScope::Menu)))
        {
            let action = chord.accept(keybindings, key, Instant::now(), KeyContext::Autocomplete);
            if self.message == WAITING_FOR_KEY {
                self.message.clear();
            }
            match action {
                ChatKey::Autocomplete(action) => {
                    list.complete(action, &mut self.draft);
                    return true;
                }
                ChatKey::Waiting => {
                    self.message = WAITING_FOR_KEY.into();
                    return true;
                }
                ChatKey::Canceled => return true,
                _ => {}
            }
        } else {
            chord.cancel();
        }
        false
    }

    pub(super) fn fill_peek_answer(
        &mut self,
        digit: char,
        row: &Row,
        question: &jobs::PeekQuestion,
    ) -> bool {
        let option = usize::from(digit as u8 - b'1');
        let Some(label) = question
            .options
            .get(option)
            .filter(|label| !label.trim().is_empty())
        else {
            return false;
        };
        self.draft.replace_text(label);
        self.peek_choice = Some(PeekDraft {
            session: row.id().to_owned(),
            question: question.id.clone(),
            option,
            filled: self.text(),
        });
        self.message.clear();
        true
    }

    pub(super) fn reorder(&mut self, row: Option<&Row>, neighbor: Option<&Row>, rows: &[Row]) {
        if let (Some(row), Some(neighbor)) = (row, neighbor)
            && row.pinned == neighbor.pinned
            && row.group == neighbor.group
        {
            let members = rows
                .iter()
                .filter(|candidate| candidate.group == row.group && candidate.pinned == row.pinned)
                .map(Row::id)
                .collect();
            self.message = status_message(
                jobs::reorder_sessions(self.directories, members, row.id(), neighbor.id()),
                "",
            );
        }
    }

    pub(super) fn reply_with_choice(&mut self, row: Option<&Row>) {
        let choice = self.peek_choice.as_ref().expect("filled reply");
        let Some(row) = row.filter(|row| self.peek && row.id() == choice.session) else {
            self.message =
                "This reply belongs to another question. Clear it before sending a new reply."
                    .into();
            return;
        };
        if self.draft.has_images() {
            self.message = "Resolve the pending question before replying with an image.".into();
            return;
        }
        let mut text = self.text();
        let option = (text == choice.filled).then_some(choice.option);
        if option.is_none() {
            let cleanup = self.draft.clean_submission(false);
            if !cleanup.ready() {
                self.message = cleanup.notice().expect("cleanup notice");
                return;
            }
            text = self.text();
        }
        match jobs::reply_to_peek_question(row.id(), &choice.question, &text, option) {
            Ok(()) => {
                self.message = "Reply sent.".into();
                self.draft.replace_text("");
                self.peek_choice = None;
            }
            Err(error) => self.message = error.to_string(),
        }
    }
}
