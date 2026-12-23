use super::*;

pub(crate) enum Start<'a> {
    Startup,
    Shell,
    Foreground(&'a str),
    Detached(&'a str),
}

pub(crate) fn run_from_startup(mode: crate::settings::LaunchMode) -> io::Result<()> {
    let dispatch = Dispatch {
        trust_project_instructions: true,
        ..Dispatch::default()
    };
    run(None, dispatch, mode, Start::Startup)
}

pub(crate) fn run(
    scope: Option<&Path>,
    mut dispatch: Dispatch,
    mode: crate::settings::LaunchMode,
    start: Start<'_>,
) -> io::Result<()> {
    let launched_here = matches!(start, Start::Startup);
    let (initial_session, mut return_to) = match start {
        Start::Startup | Start::Shell => (None, None),
        Start::Foreground(id) => (Some(id), Some(id)),
        Start::Detached(id) => (Some(id), None),
    };
    let cwd = match initial_session.map(jobs::origin).transpose()?.flatten() {
        Some(cwd) => cwd,
        None => std::env::current_dir()?,
    };
    let scope = scope.map(Path::canonicalize).transpose()?;
    let _supervisor = jobs::daemon::connect()?;
    let can_resume = scope.is_none()
        && !mode.safe
        && !mode.bare
        && !mode.restricted
        && dispatch.arguments().is_empty();
    let executable = std::env::current_exe()?;
    let directories = jobs::group_by_directory()?;
    let config = crate::claude_config_dir();
    let notification_mode = crate::settings::LaunchMode {
        workspace_approved: mode.workspace_approved || dispatch.trust_project_instructions,
        print: false,
        ..mode
    };
    let notification_settings = dispatch
        .settings(&cwd, config.as_deref(), notification_mode)
        .ok();
    let editor_context = notification_settings
        .as_ref()
        .is_some_and(crate::settings::Settings::external_editor_context);
    let vim = notification_settings
        .as_ref()
        .map_or_else(Default::default, crate::settings::Settings::vim_preferences);
    let announcement = launched_here
        .then(|| {
            notification_settings
                .as_ref()?
                .startup_company_announcement()
        })
        .flatten()
        .unwrap_or_default();
    let mut notifications = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current()
            .block_on(notifications::Notifications::new(notification_settings))
    });
    let mut dispatch_settings: Option<(PathBuf, Option<crate::settings::Settings>)> = None;
    let mut completion_inventory: InventoryCache = None;
    let mut keybindings = Keybindings::default();
    let mut shortcut_chord = ChatChord::default();
    let mut terminal = Terminal::enter(None)?;
    let mut view = View {
        selection: initial_session.map(|id| Selection::Session(id.to_owned())),
        directories,
        message: announcement,
        can_start_and_open: terminal_events::known_keyboard_protocol()
            && std::env::var_os("TERM").as_deref() != Some(OsStr::new("dumb")),
        ..View::default()
    };
    view.draft.sync_vim(&vim);
    let launch = Launch {
        executable: &executable,
        cwd: &cwd,
        config: config.as_deref(),
        mode,
        can_resume,
    };
    loop {
        if shortcut_chord.expire(Instant::now()) && view.message == WAITING_FOR_KEY {
            view.message.clear();
        }
        if let Err(error) = keybindings.refresh(config.as_deref()) {
            view.message = format!("Cannot load keybindings.json: {error}");
        }
        if view
            .removal
            .as_ref()
            .is_some_and(|pending| Instant::now() >= pending.deadline)
        {
            view.removal = None;
        }
        let size = dimensions();
        let input = view.draft.displayed_text();
        if input.is_empty() {
            view.peek_choice = None;
        }
        let active_filters =
            if view.peek || view.draft.has_images() || view.draft.has_collapsed_pastes() {
                Filters::Terms(Vec::new())
            } else {
                filters(&input)
            };
        let filtering = !active_filters.is_empty();
        let rows = view.rows()?;
        notifications.observe(&cwd, &rows, scope.as_deref());
        let lines = view.lines(&rows, scope.as_deref(), &active_filters);
        let selected = view.selected(&lines, &rows, scope.as_deref(), filtering);
        let focus = selected.map(|index| lines[index]);
        let row = focus.and_then(Line::row);
        let attach_on_enter =
            filtering && (row.is_some() || matches!(active_filters, Filters::Terms(_)));
        let target: &Path = match focus.map(Line::group) {
            Some(Group::Directory(path)) => path,
            _ => &cwd,
        };
        let query = (!view.peek
            && view.rename.is_none()
            && view.draft.vim_typing()
            && !filtering
            && view.draft.completion_at_cursor()
            && !input.trim_start().starts_with('!'))
        .then(|| completion::Query::at(&view.draft))
        .flatten();
        refresh_suggestions(
            &mut view,
            &mut completion_inventory,
            query,
            (target, filtering),
            |kind| match kind {
                completion::QueryKind::Mention => dispatch
                    .agent_definitions(target, config.as_deref(), mode)
                    .and_then(|definitions| {
                        let directories =
                            targets::directories(&cwd, rows.iter().map(Row::directory))
                                .map_err(|error| error.to_string())?;
                        Ok(completion::inventory(&definitions, directories))
                    }),
                completion::QueryKind::Command => {
                    dispatch.command_inventory(target, config.as_deref(), mode, can_resume)
                }
            },
        );
        let needs_dispatch_settings = !dispatch.settings.is_empty()
            || dispatch.overrides.fast_mode == Some(true)
            || matches!(input.trim(), "/model" | "/effort" | "/fast");
        if needs_dispatch_settings
            && dispatch_settings
                .as_ref()
                .is_none_or(|(path, _)| path != target)
        {
            dispatch_settings = Some((
                target.to_owned(),
                dispatch.settings(target, config.as_deref(), mode).ok(),
            ));
        }
        let current_settings = dispatch_settings
            .as_ref()
            .filter(|(path, _)| path == target)
            .and_then(|(_, settings)| settings.as_ref());
        let fast_hint = dispatch.fast_hint(current_settings);
        let peek = row
            .filter(|_| view.peek)
            .map(|row| jobs::peek(row.id()).unwrap_or_else(|error| (error.to_string(), None)));
        view.paint(
            &lines,
            selected,
            size,
            filtering,
            &keybindings,
            (fast_hint, peek.as_ref()),
        )?;
        let refresh = Duration::from_millis(300);
        let wait = view.removal.as_ref().map_or(refresh, |pending| {
            refresh.min(pending.deadline.saturating_duration_since(Instant::now()))
        });
        if !event::poll(wait)? {
            continue;
        }
        let event = event::read()?;
        view.draft.track_kill_sequence(&event);
        let mut key = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            Event::Paste(text) => {
                shortcut_chord.cancel();
                view.paste(&text, row);
                continue;
            }
            _ => continue,
        };
        if let Err(error) = keybindings.refresh(config.as_deref()) {
            view.message = format!("Cannot load keybindings.json: {error}");
        }
        if view.show_shortcuts && view.help_key(&mut shortcut_chord, &keybindings, key) {
            continue;
        }
        view.show_shortcuts = false;
        let clear_deadline = view.clear_deadline.take();
        let shortcut = keybindings.agent_action(key);
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let open_on_dispatch = key.code == KeyCode::Enter && key.modifiers == KeyModifiers::CONTROL;
        view.can_start_and_open |= open_on_dispatch;
        let remove_key = shortcut.is_none() && key.code == KeyCode::Char('x') && control;
        if remove_key && key.kind == KeyEventKind::Repeat {
            continue;
        }
        if view.restart.is_some() && key.code == KeyCode::Enter && key.kind == KeyEventKind::Repeat
        {
            continue;
        }
        let restart = view.restart.take();
        if restart.is_some() {
            view.message.clear();
            if key.code == KeyCode::Esc {
                view.message = "Restart canceled.".into();
                continue;
            }
        }
        if view.removal_key(key, remove_key, &mut return_to) {
            continue;
        }
        if view.rename.is_none() {
            match view.draft.exit_confirmation.input(
                &Event::Key(key),
                input.is_empty(),
                Instant::now(),
            ) {
                Decision::Exit => break,
                Decision::Pending => {
                    view.exit_confirmation = None;
                    continue;
                }
                Decision::Pass => {}
            }
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if view.rename.is_some() {
            view.rename_key(key, control, plain);
            continue;
        }
        let empty = input.is_empty();
        if view.suggestion_key(&mut shortcut_chord, &keybindings, key) {
            continue;
        }
        if let Some(shortcut) = shortcut {
            if shortcut == Shortcut::ExternalEditor {
                let edited = terminal.suspend(|| {
                    let reply = if editor_context
                        && view.peek
                        && let Some(row) = row
                    {
                        jobs::saved_session(row.id())?
                            .and_then(|saved| crate::tui::copy::response(&saved.messages, 0))
                    } else {
                        None
                    };
                    editor::edit_draft_with_reference(&view.text(), reply.as_deref())
                })?;
                match edited {
                    Ok(edited) => {
                        view.draft.apply_agent_external_edit(&edited);
                        view.message.clear();
                    }
                    Err(error) => view.message = error.to_string(),
                }
            } else if !matches!(shortcut, Shortcut::PreviousGroup | Shortcut::NextGroup)
                || !(filtering || view.peek && !empty)
            {
                view.apply_shortcut(shortcut, key, &lines, selected, row);
            }
            continue;
        }
        if empty
            && key.modifiers.is_empty()
            && let KeyCode::Char(digit @ '1'..='9') = key.code
            && let Some(row) = row
            && let Some((_, Some(question))) = &peek
            && view.fill_peek_answer(digit, row, question)
        {
            continue;
        }
        let navigation = empty
            && key.modifiers.is_empty()
            && (matches!(
                key.code,
                KeyCode::Right | KeyCode::Home | KeyCode::End | KeyCode::Char('?')
            ) || key.code == KeyCode::Char(' ') && row.is_some());
        if view.draft.vim_mode().is_some() && !navigation {
            let prefix = if view.peek {
                "Reply › "
            } else {
                "New task › "
            };
            let width = usize::from(size.0)
                .saturating_sub(prefix.width() + 1)
                .max(1);
            let layout = view.draft.layout(width);
            match view.draft.vim_key(key, &layout) {
                VimKey::Pass(mapped) => key = mapped,
                VimKey::Error(message) => {
                    view.message = message.to_owned();
                    continue;
                }
                _ => continue,
            }
        }
        if let Some(result) = view.draft.edit_readline(key) {
            if key.code == KeyCode::Char('y') {
                view.message = result.err().unwrap_or_default().to_owned();
            }
            continue;
        }
        let mut attach = None;
        let mut keep_draft = false;
        let mut child = None;
        let mut resume = false;
        let mut resume_reply = None;
        let submitted;
        let clipboard;
        match key.code {
            KeyCode::Tab if empty && !view.peek && key.modifiers.is_empty() => {
                match dispatch.browse_agent(target, config.as_deref(), mode) {
                    Ok(Some(mention)) => {
                        view.draft.insert(&mention);
                        view.message.clear();
                    }
                    Ok(None) => {}
                    Err(error) => view.message = error.to_string(),
                }
            }
            KeyCode::Esc if !empty => {
                let now = Instant::now();
                if clear_deadline.is_some_and(|deadline| now < deadline) {
                    let cleared = view.draft.take_queued();
                    view.draft.remember_cut(cleared);
                    view.message = "Cleared · Ctrl+Y to restore".into();
                } else {
                    view.clear_deadline = Some(now + INPUT_CONFIRMATION_TIME);
                }
            }
            KeyCode::Esc if view.peek => view.peek = false,
            KeyCode::Esc => {
                let Some(id) = return_to.take() else { break };
                attach = Some(id.to_owned());
            }
            KeyCode::Char('d') if exit_confirmation::control_d(key) && !empty => {
                view.draft.delete()
            }
            KeyCode::Char('c') if control => {
                let now = Instant::now();
                if view
                    .exit_confirmation
                    .is_some_and(|deadline| now < deadline)
                {
                    break;
                }
                if !empty {
                    let cleared = view.draft.take_queued();
                    view.draft.remember_cut(cleared);
                }
                view.exit_confirmation = Some(now + INPUT_CONFIRMATION_TIME);
            }
            KeyCode::Up | KeyCode::Down if plain && key.modifiers.contains(KeyModifiers::SHIFT) => {
                let neighbor = selected
                    .and_then(|index| match key.code {
                        KeyCode::Up => index.checked_sub(1),
                        _ => Some(index + 1),
                    })
                    .and_then(|index| lines.get(index))
                    .and_then(|line| line.row());
                view.reorder(row, neighbor, &rows);
            }
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown
                if key.modifiers.is_empty() =>
            {
                let page = usize::from(
                    size.1
                        .saturating_sub(5 + view.preview_height(size.1, row))
                        .max(1),
                );
                let next = moved_selection(
                    &lines,
                    (selected, focus),
                    key.code,
                    page,
                    filtering || view.peek,
                );
                view.select(next);
                view.message.clear();
            }
            KeyCode::Home if empty => view.select(lines.first().copied()),
            KeyCode::End if empty => view.select(lines.last().copied()),
            KeyCode::Char(digit @ '1'..='9') if key.modifiers == KeyModifiers::ALT => {
                let directory = scope
                    .as_deref()
                    .unwrap_or(row.map_or(target, Row::directory));
                let index = digit as usize - '1' as usize;
                if let Some(next) = lines
                    .iter()
                    .filter_map(|line| line.row())
                    .filter(|row| row.directory() == directory)
                    .nth(index)
                {
                    view.select(Some(Line::Session(next)));
                    attach = Some(next.id().to_owned());
                    keep_draft = true;
                    return_to = None;
                }
            }
            KeyCode::Char(' ') if plain && empty && row.is_some() => view.peek = !view.peek,
            KeyCode::Char('x') if remove_key => {
                view.prepare_removal(focus, &rows, scope.as_deref(), &active_filters);
            }
            KeyCode::Char('?') if plain && empty => {
                view.show_shortcuts = true;
            }
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                view.draft.newline_on_enter(true);
            }
            KeyCode::Enter if key.modifiers.is_empty() && view.draft.newline_on_enter(false) => {}
            KeyCode::Char('j') if control => view.draft.insert("\n"),
            KeyCode::Enter if empty && row.is_none() => {
                if let Some(Line::Header(group)) = focus
                    && !view.collapsed.remove(group)
                {
                    view.collapsed.insert(group.clone());
                }
            }
            KeyCode::Enter if !empty && view.peek_choice.is_some() => view.reply_with_choice(row),
            code @ (KeyCode::Right | KeyCode::Enter)
                if empty || code == KeyCode::Right && filtering || attach_on_enter =>
            {
                attach = row.map(|row| row.id().to_owned());
                if attach.is_some() {
                    return_to = None;
                }
            }
            KeyCode::Enter if !input.trim().is_empty() => {
                let collapsed = view.draft.has_collapsed_pastes();
                if !view.peek || row.is_some_and(|row| row.field("kind") != "shell") {
                    let cleanup = view.draft.clean_submission(!view.draft.has_images());
                    if let Some(notice) = cleanup.notice() {
                        view.message = notice;
                    }
                    if !cleanup.ready() {
                        continue;
                    }
                }
                submitted = view.text();
                let prompt = submitted.trim();
                if prompt.is_empty() {
                    continue;
                }
                let payload = if view.draft.has_pasted_input() {
                    submitted.as_str()
                } else {
                    prompt
                };
                clipboard = view.draft.clipboard_draft();
                let (command, argument) = clipboard
                    .as_ref()
                    .map_or_else(|| split_command(prompt), |_| ("", prompt));
                match submit(
                    launch,
                    &mut dispatch,
                    &mut view,
                    Submission {
                        prompt,
                        payload,
                        command,
                        argument,
                        clipboard: clipboard.as_ref(),
                        collapsed,
                        open_on_dispatch,
                        row,
                        target,
                        rows: &rows,
                        current_settings,
                    },
                )? {
                    Submitted::Handled => {}
                    Submitted::Skip => continue,
                    Submitted::Exit => break,
                    Submitted::Resume => resume = true,
                    Submitted::Reply(id) => resume_reply = Some((id, payload, clipboard.as_ref())),
                    Submitted::Launch(launched) => child = Some(*launched),
                }
            }
            KeyCode::Backspace => view.draft.backspace(),
            KeyCode::Delete => view.draft.delete(),
            KeyCode::Left => view.draft.left(),
            KeyCode::Right => view.draft.right(),
            KeyCode::Home => view.draft.home(),
            KeyCode::End => view.draft.end(),
            KeyCode::Char(character) if plain => view.draft.insert_char(character),
            _ => (),
        }
        if let Some((id, prompt, clipboard)) = resume_reply {
            terminal.suspend(|| {
                let trusted = dispatch.trust_project_instructions.then_some(cwd.as_path());
                match jobs::resume_reply(id, prompt, clipboard, mode, trusted) {
                    Ok(outcome) => {
                        view.draft.clear();
                        view.message = match outcome {
                            jobs::ReplyOutcome::Sent => "Reply sent.".into(),
                            jobs::ReplyOutcome::Deferred => {
                                "Reply saved for the next start.".into()
                            }
                        };
                    }
                    Err(error) => view.message = error.to_string(),
                }
            })?;
        } else if resume {
            let repository = Repository::open(&cwd).ok();
            match pick_saved_session(&cwd, repository.as_ref(), &rows) {
                Ok(Some(path)) => {
                    let result = terminal.suspend(|| {
                        resume_past_session(
                            &cwd,
                            repository.as_ref(),
                            &path,
                            dispatch.trust_project_instructions,
                        )
                    })?;
                    match result {
                        Ok(id) => {
                            view.message = format!("Resumed background session {}", &id[..8]);
                            view.selection = Some(Selection::Session(id));
                            view.draft.clear();
                        }
                        Err(error) => view.message = error.to_string(),
                    }
                }
                Ok(None) => view.draft.clear(),
                Err(error) => view.message = error.to_string(),
            }
        } else if child.is_some() || attach.is_some() {
            terminal.suspend(|| {
                if let Some(child) = child {
                    match child.run() {
                        Ok((message, attach_id)) => {
                            view.message = message;
                            view.draft.clear();
                            if let Some(id) = attach_id {
                                view.selection = Some(Selection::Session(id.clone()));
                                return_to = None;
                                attach = Some(id);
                            }
                        }
                        Err(error) => view.message = error.to_string(),
                    }
                }
                if let Some(id) = attach {
                    let trusted = dispatch.trust_project_instructions.then_some(cwd.as_path());
                    let confirm = restart
                        .as_ref()
                        .filter(|_| key.code == KeyCode::Enter && key.modifiers.is_empty());
                    let result =
                        jobs::attach(&id, mode, trusted, confirm, dispatch.verbose, |cwd| {
                            dispatch.settings(cwd, config.as_deref(), notification_mode)
                        });
                    notifications.rebase();
                    match result {
                        Ok(jobs::AttachOutcome::Detached(_)) => {
                            view.message.clear();
                            if !keep_draft {
                                view.draft.clear();
                            }
                        }
                        Ok(jobs::AttachOutcome::ConfirmRestart(confirmation)) => {
                            view.restart = Some(confirmation);
                            view.message = "Press Enter again to restart this session fresh".into();
                        }
                        Err(error) => view.message = error.to_string(),
                    }
                }
            })?;
        }
    }
    drop(terminal);
    notifications.finish();
    Ok(())
}

pub(super) fn status_message(result: io::Result<()>, success: &str) -> String {
    result.map_or_else(|error| error.to_string(), |()| success.to_owned())
}
