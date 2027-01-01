use super::*;
use crate::tui::RecallLimit;

impl WorkingInput<'_> {
    pub(super) fn edit(
        &mut self,
        editor: &mut Editor,
        matches: &mut WorkingMatches,
        side: Option<&side_questions::Work<'_>>,
        thinking: &mut Option<bool>,
        footer: &WorkingFooter<'_>,
    ) -> io::Result<Option<WorkingCommand>> {
        let mut input = WORKING_INPUT.lock().expect("terminal input lock");
        let inserted = thinking.is_none()
            && self
                .workspace
                .ide
                .is_some_and(|ide| editor.insert_ide_mentions(ide, self.workspace.cwd));
        if inserted {
            *matches = self.find_matches(editor);
        }
        let now = Instant::now();
        let exit_expired = editor.exit_confirmation.expire(now);
        if self.chat.chord.expire(now) {
            self.shortcut_notice = Some(SEQUENCE_TIMED_OUT.to_owned());
            input.take();
        }
        let repaint = std::mem::take(&mut self.repaint);
        let redraw = self.sync_footer(footer) || inserted || exit_expired || repaint;
        let display_changed = input.as_ref().is_some_and(|(prompt, _)| {
            prompt.fullscreen() != (footer.focus || footer.fullscreen.is_some())
        });
        if display_changed {
            input.take();
        }
        if repaint
            && let Some((prompt, _)) = input.as_mut()
            && let Some(crate::tui::PromptDisplay::Focus(content, ..)) = &mut prompt.display
        {
            *content = self
                .transcript
                .map_or_else(Default::default, Live::focus_content);
        }
        let current = activity();
        let activity_changed = current != self.drawn_activity.replace(current.clone());
        if input.is_none() {
            let mut prompt = self.open_prompt(footer)?;
            prompt.poll_diff();
            let layout = self.draw(&mut prompt, editor, footer, matches, *thinking)?;
            *input = Some((prompt, layout));
        } else {
            let (prompt, layout) = input.as_mut().expect("working input initialized");
            if prompt.poll_diff().1 || redraw || activity_changed || prompt.theme_changed() {
                *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
            }
        }
        let (prompt, layout) = input.as_mut().expect("working input initialized");
        while event::poll(Duration::ZERO)? {
            let event = event::read()?;
            prompt.pointer_event = matches!(
                event,
                Event::Mouse(_) | Event::FocusLost | Event::FocusGained
            );
            record_input(&event);
            editor.track_kill_sequence(&event);
            if thinking.is_none()
                && editor.history_search.is_none()
                && prompt.shortcut_help_input(
                    &event,
                    editor,
                    &mut self.chat,
                    (true, self.slash_commands),
                    &mut self.shortcut_notice,
                )
            {
                *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
                continue;
            }
            if thinking.is_none() && editor.history_search.is_none() {
                let empty = editor.text().is_empty();
                match editor
                    .exit_confirmation
                    .input(&event, empty, Instant::now())
                {
                    Decision::Exit => return Ok(Some(WorkingCommand::Exit)),
                    Decision::Pending => {
                        self.chat.chord.cancel();
                        *layout =
                            prompt.draw_working(editor, footer, matches.suggestions(), None)?;
                        continue;
                    }
                    Decision::Pass => {}
                }
            }
            let (mut event, history_submit) = match editor.history_event(&event, &mut self.chat) {
                history_search::Action::Pass => (event, false),
                history_search::Action::Submit => (
                    Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                    true,
                ),
                action => {
                    if matches!(action, history_search::Action::Redraw) {
                        prompt.redraw_requested = true;
                    }
                    if matches!(action, history_search::Action::Close) {
                        *matches = self.find_matches(editor);
                    }
                    *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
                    continue;
                }
            };
            let completion_scope = if thinking.is_none() && !history_submit {
                matches.suggestions().scope(prompt.fullscreen())
            } else {
                None
            };
            let vim_menu = VimMenu::new(editor, completion_scope);
            let completion_key = vim_menu.input(editor, &event, &mut self.chat);
            if thinking.is_none()
                && !history_submit
                && let Event::Key(key) = event
                && completion_key.is_none()
                && !self.chat.completion_handles_escape(key, completion_scope)
            {
                match editor.vim_key(key, layout) {
                    VimKey::Pass(key) => event = Event::Key(key),
                    result => {
                        self.chat.chord.cancel();
                        self.shortcut_notice = match result {
                            VimKey::Search => {
                                editor.search_history(
                                    self.workspace.cwd,
                                    prompt.fullscreen(),
                                    &self.chat,
                                );
                                None
                            }
                            VimKey::Error(message) => Some(message.to_owned()),
                            _ => None,
                        };
                        if !vim_menu.remains_visible(editor) {
                            *matches = self.find_matches(editor);
                        }
                        *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
                        continue;
                    }
                }
            }
            match event {
                event
                    if prompt.hover(&event)
                        || matches!(event, Event::Mouse(mouse) if prompt.scroll_mouse(mouse, &mut self.chat, Some(self.workspace))?) =>
                {
                    *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
                    continue;
                }
                Event::Mouse(mouse)
                    if thinking.is_none()
                        && (prompt.click_completion(mouse, editor, matches.suggestions())
                            || prompt.click_draft(mouse, editor, layout)) =>
                {
                    self.chat.chord.cancel();
                    self.shortcut_notice = None;
                }
                Event::Key(key)
                    if thinking.is_some()
                        && key.kind != KeyEventKind::Release
                        && prompt.selection_key(key)? =>
                {
                    *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
                    continue;
                }
                Event::Paste(text) if thinking.is_none() => {
                    self.chat.chord.cancel();
                    self.shortcut_notice = None;
                    editor.insert_paste(&text);
                }
                Event::Key(key) if key.kind != KeyEventKind::Release && thinking.is_some() => {
                    let selected = thinking.as_mut().expect("thinking choice is open");
                    if let Some(command) = self.thinking_choice(key, selected) {
                        return Ok(Some(command));
                    }
                }
                Event::Key(mut key) if key.kind != KeyEventKind::Release => {
                    let (binding, notice) = if history_submit {
                        (ChatKey::Submit, None)
                    } else if let Some(binding) = completion_key {
                        binding
                    } else {
                        self.chat.accept_with_completion(
                            key,
                            prompt.key_context(),
                            completion_scope,
                        )
                    };
                    self.shortcut_notice = notice;
                    prompt.completion_hint = self.chat.completion_hint();
                    if let ChatKey::Autocomplete(action) = binding {
                        self.autocomplete(editor, matches, action, prompt.fullscreen());
                        *layout =
                            prompt.draw_working(editor, footer, matches.suggestions(), None)?;
                        continue;
                    }
                    if prompt.diff_key(key, &binding) {
                        *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
                        continue;
                    }
                    if binding == ChatKey::Redraw {
                        prompt.redraw_requested = true;
                        *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
                        continue;
                    }
                    let rebound = if let ChatKey::Scroll(action) = binding {
                        prompt.scroll_binding(action)?
                    } else {
                        false
                    };
                    if rebound
                        || !matches!(binding, ChatKey::Waiting | ChatKey::Canceled)
                            && (prompt.selection_key(key)? || prompt.scroll_output(key))
                    {
                        self.chat.chord.cancel();
                        *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
                        continue;
                    }
                    let explicit_submit = binding == ChatKey::Submit;
                    match binding {
                        ChatKey::KillAgents => {
                            if key.kind == KeyEventKind::Press {
                                return Ok(Some(WorkingCommand::KillAgents));
                            }
                            continue;
                        }
                        ChatKey::HistorySearch => {
                            editor.search_history(
                                self.workspace.cwd,
                                prompt.fullscreen(),
                                &self.chat,
                            );
                            *layout =
                                prompt.draw_working(editor, footer, matches.suggestions(), None)?;
                            continue;
                        }
                        ChatKey::ExternalEditor => return Ok(Some(WorkingCommand::EditDraft)),
                        ChatKey::Stash => return Ok(Some(WorkingCommand::Stash)),
                        ChatKey::PasteImage => {
                            if key.kind == KeyEventKind::Press {
                                self.shortcut_notice = editor.paste_image();
                            }
                        }
                        ChatKey::QueueSubmit | ChatKey::SendNow => {
                            if self.clean_submission(editor) {
                                return Ok(self.queue(
                                    editor,
                                    matches,
                                    self.slash_commands,
                                    binding == ChatKey::SendNow,
                                ));
                            }
                            *matches = self.find_matches(editor);
                            *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
                            continue;
                        }
                        ChatKey::Command(command) => {
                            if !self.slash_commands
                                || !crate::tui::chat_command_available(
                                    &command,
                                    self.skills,
                                    Some(self.mcp),
                                )
                            {
                                continue;
                            }
                            return Ok(Some(if self.immediate_model_setting(&command) {
                                WorkingCommand::ModelSetting(command)
                            } else {
                                WorkingCommand::Deferred(QueuedDraft::command(command))
                            }));
                        }
                        ChatKey::Waiting | ChatKey::Canceled => {
                            *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
                            continue;
                        }
                        binding => key = crate::tui::chat_edit_event(editor, key, binding),
                    }
                    if self.agents_shortcut
                        && key.code == KeyCode::Left
                        && key.modifiers.is_empty()
                        && editor.text().is_empty()
                    {
                        return Ok(Some(WorkingCommand::ToggleAgents));
                    }
                    if key.code == KeyCode::Char('b')
                        && key.modifiers == KeyModifiers::CONTROL
                        && self.background_shell.is_some_and(BackgroundKey::request)
                    {
                        break;
                    }
                    if self.transcript.is_some() && transcript::shortcut(key) {
                        return Ok(Some(WorkingCommand::OpenTranscript));
                    }
                    if self.has_model_controls && thinking_key(key) {
                        return Ok(Some(WorkingCommand::OpenThinking));
                    }
                    if checklist_key(key) {
                        self.checklist.toggle_expanded();
                        *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
                        continue;
                    }
                    if self.has_permission_controls && cycle_permission_key(key) {
                        return Ok(Some(WorkingCommand::CyclePermissions));
                    }
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        if let Some(interrupt) = active_interrupt() {
                            interrupt.request();
                        }
                        break;
                    }
                    let enter_completion =
                        !explicit_submit && key.code == KeyCode::Enter && key.modifiers.is_empty();
                    let accepted_mention = enter_completion && matches.mentions && matches.selected;
                    if accepted_mention {
                        editor.replace_text(&matches.entries[0]);
                        *matches = self.find_matches(editor);
                    }
                    if accepted_mention
                        || enter_completion
                            && Commands::accept_selected(&mut matches.mid_commands, editor)
                    {
                        *layout =
                            prompt.draw_working(editor, footer, matches.suggestions(), None)?;
                        continue;
                    }
                    if side.is_some_and(side_questions::Work::is_pending)
                        && key.code == KeyCode::Esc
                    {
                        return Ok(Some(WorkingCommand::Cancel));
                    }
                    if key.code == KeyCode::Esc && key.modifiers.is_empty() {
                        if let Some(interrupt) = active_interrupt() {
                            interrupt.request();
                        }
                        break;
                    }
                    if key.code == KeyCode::Tab
                        && key.modifiers.is_empty()
                        && self.dismissed.unchanged(editor)
                    {
                        continue;
                    }
                    if key.code == KeyCode::Up && key.modifiers.is_empty() && layout.cursor_row == 0
                    {
                        let mut limit = RecallLimit::new(editor.image_bytes());
                        let recalled = self
                            .pending_inputs
                            .recall(editor.text().is_empty(), &mut limit);
                        self.recall_limited = limit.reached();
                        if self.recall_limited || !recalled.is_empty() {
                            return Ok(Some(WorkingCommand::RecallQueued(recalled)));
                        }
                    }
                    let action = if explicit_submit {
                        Action::Submit
                    } else if let Some(result) = editor.edit_readline(key) {
                        self.shortcut_notice = result.err().map(str::to_owned);
                        Action::Continue
                    } else {
                        edit_key(editor, key, layout)
                    };
                    if matches!(action, Action::Submit) && self.clean_submission(editor) {
                        let command = self.submitted_command(editor, side);
                        if let Some(command) = command {
                            editor.clear();
                            *matches = WorkingMatches::default();
                            return Ok(Some(command));
                        }
                        if let Some(command) = self.queue(editor, matches, false, false) {
                            return Ok(Some(command));
                        }
                    }
                }
                Event::Resize(..) => {}
                _ => continue,
            }
            if !vim_menu.remains_visible(editor) {
                *matches = self.find_matches(editor);
            }
            *layout = self.draw(prompt, editor, footer, matches, *thinking)?;
        }
        Ok(None)
    }

    fn draw(
        &self,
        prompt: &mut Prompt,
        editor: &Editor,
        footer: &WorkingFooter<'_>,
        matches: &WorkingMatches,
        thinking: Option<bool>,
    ) -> io::Result<DraftLayout> {
        prompt.draw_working(
            editor,
            footer,
            matches.suggestions(),
            self.hint(thinking, matches),
        )
    }

    fn thinking_choice(&mut self, key: KeyEvent, selected: &mut bool) -> Option<WorkingCommand> {
        if matches!(key.code, KeyCode::Char('c' | 'd'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return Some(WorkingCommand::CloseThinking);
        }
        let (binding, notice) = self
            .chat
            .accept_in(key, KeyContext::Confirmation { text_field: false });
        self.shortcut_notice = notice;
        match binding {
            ChatKey::Confirm(ConfirmKey::Previous | ConfirmKey::Next) => {
                *selected = !*selected;
                None
            }
            ChatKey::Confirm(ConfirmKey::Yes) => Some(WorkingCommand::SetThinking(*selected)),
            ChatKey::Confirm(ConfirmKey::No) => Some(WorkingCommand::CloseThinking),
            ChatKey::Pass if key.code == KeyCode::Char('1') && key.modifiers.is_empty() => {
                Some(WorkingCommand::SetThinking(true))
            }
            ChatKey::Pass if key.code == KeyCode::Char('2') && key.modifiers.is_empty() => {
                Some(WorkingCommand::SetThinking(false))
            }
            _ => None,
        }
    }

    fn submitted_command(
        &self,
        editor: &mut Editor,
        side: Option<&side_questions::Work<'_>>,
    ) -> Option<WorkingCommand> {
        let draft: String = editor.text().iter().collect();
        if self.slash_commands && !editor.has_images() {
            crate::background_prompt(&draft)
                .filter(|(copy, _)| !copy)
                .map(|_| WorkingCommand::Background(draft.clone()))
                .or_else(|| {
                    add_dir_command(&draft)
                        .map(|path| WorkingCommand::AddDirectory(path.to_owned()))
                })
                .or_else(|| {
                    side.and_then(|_| side_question(&draft))
                        .map(|question| WorkingCommand::Ask(question.to_owned()))
                })
                .or_else(|| {
                    self.immediate_model_setting(&draft)
                        .then(|| WorkingCommand::ModelSetting(draft.clone()))
                })
                .or_else(|| {
                    (model_controls::Command::parse(&draft).is_some()
                        || color_command(&draft).is_some())
                    .then(|| WorkingCommand::Deferred(editor.take_queued()))
                })
                .or_else(|| {
                    background_tasks::Command::parse(&draft)
                        .map(|_| WorkingCommand::Tasks(draft.clone()))
                })
                .or_else(|| {
                    permission_controls::Command::parse(&draft)
                        .filter(|_| self.has_permission_controls)
                        .map(|command| match command {
                            permission_controls::Command::Plan(argument)
                                if !argument.is_empty() =>
                            {
                                WorkingCommand::Deferred(editor.take_queued())
                            }
                            _ => WorkingCommand::Permission(draft.clone()),
                        })
                })
        } else {
            None
        }
    }

    fn sync_footer(&mut self, footer: &WorkingFooter<'_>) -> bool {
        let verb_changed = self.verb != footer.verb;
        let tip = footer.tip.as_ref().map(VisibleTip::text);
        let tip_changed = self.tip.as_deref() != tip;
        let changed = crate::tui::tick_footer(footer.command.as_ref(), footer.branch.as_ref())
            || self.goal_seconds != footer.goal_seconds
            || verb_changed
            || tip_changed;
        self.goal_seconds = footer.goal_seconds;
        if verb_changed {
            self.verb.clear();
            self.verb.push_str(footer.verb);
        }
        if tip_changed {
            self.tip = tip.map(str::to_owned);
        }
        changed
    }

    fn open_prompt(&mut self, footer: &WorkingFooter<'_>) -> io::Result<Prompt> {
        let mut prompt = Prompt::enter()?;
        self.shortcut_notice = self.chat.refresh_notice().or(self.shortcut_notice.take());
        prompt.completion_hint = self.chat.completion_hint();
        prompt.selection = self.selection.clone();
        prompt.wheel = footer.wheel.clone();
        execute!(prompt.out, MoveToColumn(0))?;
        prompt.response_line = self.response_line.cloned();
        prompt.session_color = self.session_color;
        prompt.bottom_hint = self.chat.scroll_bottom_hint();
        prompt.checklist = Some(self.checklist.clone());
        if footer.focus {
            prompt.display = Some(crate::tui::PromptDisplay::Focus(
                self.transcript
                    .map_or_else(Default::default, Live::focus_content),
                None,
                footer.copy_on_select,
            ));
        } else if let Some(scroll) = footer.fullscreen {
            prompt.display = Some(crate::tui::PromptDisplay::Fullscreen {
                transcript: self.transcript.cloned(),
                verbose: footer.verbose,
                scroll: scroll.clone(),
                auto_scroll: footer.auto_scroll,
                copy_on_select: footer.copy_on_select,
                notice: None,
                diff_panel: footer.diff_panel.clone(),
            });
        }
        Ok(prompt)
    }
}
