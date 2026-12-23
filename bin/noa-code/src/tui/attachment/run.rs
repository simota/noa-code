use super::*;

pub(crate) fn run(
    name: Option<&str>,
    short_id: &str,
    attached: &mut Attachment,
    settings: &crate::settings::Settings,
    verbose: bool,
    history: Option<transcript::Transcript>,
) -> io::Result<bool> {
    let mut title = name.unwrap_or(short_id).to_owned();
    let use_name = settings.terminal_title_from_rename();
    let wheel = settings.wheel_preferences();
    let mut terminal = Terminal::enter(Some(wheel.clone()))?;
    let tab = TerminalTab::enter_attachment(
        !settings.terminal_title_disabled(),
        settings.terminal_progress_preference().0,
    );
    if tab.needs_probe() {
        event::request_program_status();
    }
    let mut reporter = Reporter::from_env();
    let mut last_report = None;
    let mut last_result = attached.last_result().map(|result| result.id);
    let saved = attached.saved()?;
    let transcript_path = attached.stash_job().transcript()?;
    let cwd = saved
        .as_ref()
        .map(|saved| saved.config.cwd.clone())
        .or_else(|| attached.stash_job().cwd().ok());
    let max_prose_width = settings.max_prose_width();
    let time_format = settings.time_format_preference().0;
    let mut view = View {
        lines: history.map_or_else(VecDeque::new, |history| {
            history
                .with_time_format(time_format.clone())
                .dimmed_tail(OUTPUT_LINES, max_prose_width)
        }),
        max_prose_width,
        footer_links: settings.footer_links(),
        show_turn_duration: settings.show_turn_duration_preference().0,
        full_peer_messages: settings.verbose_output(verbose).enabled(),
        time_format,
        issue_host: cwd.as_deref().and_then(issue_links::Host::for_directory),
        goal: GoalState::from_saved(saved.as_ref()),
        focus: settings.focus_view(verbose),
        follow_disabled: !settings.auto_scroll_preference().0,
        copy_on_select: settings.copy_on_select(),
        links: file_preview::Links {
            enabled: terminal
                .mouse()
                .is_some_and(crate::tui::mouse::Capture::clicks_enabled),
            files: file_preview::available(),
            ..file_preview::Links::default()
        },
        ..View::default()
    };
    if let Some(saved) = &saved {
        view.draft = Editor::with_session_history(crate::sessions::editor_history(
            &saved.messages,
            &saved.task_inputs,
            &saved.context.recalled_prompts,
            crate::sessions::HistoryTranscript::Current(transcript_path.as_deref()),
        ));
    }
    view.draft.sync_vim(&settings.vim_preferences());
    view.draft.bind_transcript(transcript_path.as_deref());
    if let Some(cwd) = &cwd {
        view.draft.bind_history_directory(cwd);
    }
    let tab_title = name.filter(|_| use_name).or_else(|| {
        let saved = saved.as_ref()?;
        saved
            .context
            .generated_title
            .as_deref()
            .or_else(|| crate::sessions::first_user_task(&saved.messages, &saved.task_inputs))
    });
    TerminalTab::set_title(tab_title);
    let mut has_tab_title = tab_title.is_some();
    let mut exit_key = None;
    let mut redraw = true;
    let mut last_frame = ("", (0, 0));
    let mut last_goal = None;
    let mut layout = view.draft.layout(1);
    let mut questions: Option<(String, Option<questionnaire::Panel>)> = None;
    view.connect_side_questions(attached);
    let command_context = Context {
        settings,
        verbose,
        wheel: &wheel,
        max_prose_width,
        use_name,
    };
    loop {
        redraw |= view.update_side_panel();
        let events = attached.poll()?;
        redraw |= view.refresh_focus(attached);
        redraw |= !events.is_empty();
        view.receive_events(attached, events, terminal.mouse())?;
        let (state, background) = attached.status()?;
        let mut result = None;
        if state == AttachmentState::Idle
            && let Some(new) = attached.last_result()
            && last_result.as_deref() != Some(&new.id)
        {
            last_result = Some(new.id);
            result = Some(new.failed);
            if !has_tab_title && let Some(saved) = attached.saved()? {
                let generated = saved.context.generated_title.as_deref().or_else(|| {
                    crate::sessions::first_user_task(&saved.messages, &saved.task_inputs)
                });
                TerminalTab::set_title(generated);
                has_tab_title = generated.is_some();
            }
        }
        let report = agent_state(state, result);
        if last_report != Some((report, background)) {
            reporter.report_with_background(report, background);
            last_report = Some((report, background));
        }
        let status = state.label();
        redraw |= view.cancel_stopped_requests(state);
        let question = attached.pending_prompt();
        let request = question.as_ref().map(|(id, _, _)| *id);
        let approval_clicks = question
            .as_ref()
            .is_some_and(|(_, _, permission)| *permission)
            && terminal
                .mouse()
                .is_some_and(crate::tui::mouse::Capture::clicks_enabled);
        let approval_comments = !crate::tui::screen_reader::enabled()
            && attached.pending_permission_supports_comments();
        if view.approval.as_deref() != request {
            view.sync_approval(request);
            if approval_comments {
                view.approval_buttons =
                    approval_choices::Buttons::prompt(approval_choices::PromptOptions {
                        buttons: approval_choices::Options::Standard,
                        comments: true,
                    });
            }
            redraw = true;
        }
        let now = Instant::now();
        redraw |= view.draft.exit_confirmation.expire(now);
        if view.chat.chord.expire(now) {
            view.notice = SEQUENCE_TIMED_OUT.to_owned();
            redraw = true;
        }
        let size = dimensions();
        let pending_question = (state == AttachmentState::Question
            && !crate::tui::screen_reader::enabled())
        .then(|| attached.pending_question())
        .flatten();
        let displayed = questions.as_ref().map(|(id, _)| id.as_str());
        if displayed != pending_question.map(|(id, _)| id) {
            questions = pending_question.map(|(id, request)| {
                (
                    id.to_owned(),
                    questionnaire::Panel::attached(request, &settings.vim_preferences()),
                )
            });
            redraw = true;
        }
        if let Some((id, Some(panel))) = &mut questions {
            if redraw || size != last_frame.1 {
                panel.paint(size, None, terminal.mouse())?;
                last_frame = (status, size);
                redraw = false;
            }
            if !event::poll(Duration::from_millis(80))? {
                continue;
            }
            let input = event::read()?;
            if matches!(&input, Event::Key(key)
                if key.code == KeyCode::Char('z')
                    && key.modifiers.contains(KeyModifiers::CONTROL)
                    && key.kind != KeyEventKind::Release)
            {
                return Ok(false);
            }
            let action = panel.input(input, terminal.mouse(), None);
            match action {
                questionnaire::Input::Unchanged => continue,
                questionnaire::Input::Redraw => (),
                questionnaire::Input::Submit | questionnaire::Input::Cancel => {
                    let answer =
                        matches!(action, questionnaire::Input::Submit).then(|| panel.answer(false));
                    if let Err(error) = attached.submit_question(id, answer) {
                        panel.show_error(error);
                    }
                }
                questionnaire::Input::Edit(draft) => {
                    let edited = terminal.suspend(|| crate::tui::editor::edit_draft(&draft))?;
                    panel.finish_edit(edited);
                }
            }
            redraw = true;
            continue;
        }
        redraw |= view.maybe_open_diff(attached, state, size);
        redraw |= view.poll_file_preview();
        redraw |= view.diff_panel.poll();
        if let Some(detach) = view.overlay(
            attached,
            terminal.mouse(),
            (status, size),
            &mut redraw,
            &mut last_frame,
        )? {
            if detach {
                return Ok(true);
            }
            continue;
        }
        let goal = view.goal.elapsed(status, crate::wall_clock::unix_millis());
        if redraw || last_frame != (status, size) || last_goal != goal {
            view.scroll.disclosure_enabled = terminal
                .mouse()
                .is_some_and(crate::tui::mouse::Capture::clicks_enabled);
            let (painted_layout, prompt_visible) = view.paint(
                &title,
                (status, goal),
                (
                    question.as_ref().map(|(_, text, _)| text.as_str()),
                    approval_clicks,
                ),
                size,
            )?;
            layout = painted_layout;
            if prompt_visible {
                attached.mark_peer_review_displayed()?;
            }
            last_frame = (status, size);
            last_goal = goal;
            redraw = false;
        }
        if !event::poll(Duration::from_millis(80))? {
            continue;
        }
        let event = event::read()?;
        if !matches!(event, Event::Mouse(_)) {
            view.link_mouse.cancel();
        }
        match view.approval_event(attached, &event, approval_comments, terminal.mouse()) {
            Step::Pass => {}
            Step::Redraw => {
                redraw = true;
                continue;
            }
            Step::Exit => return Ok(true),
        }
        view.draft.track_kill_sequence(&event);
        if view.draft.history_search.is_none() {
            let empty = view.draft.text().is_empty();
            match view
                .draft
                .exit_confirmation
                .input(&event, empty, Instant::now())
            {
                Decision::Exit => return Ok(true),
                Decision::Pending => {
                    if exit_key.take().is_some() {
                        view.notice.clear();
                    }
                    view.chat.chord.cancel();
                    redraw = true;
                    continue;
                }
                Decision::Pass => {}
            }
        }
        if !matches!(
            view.draft.history_event(&event, &mut view.chat),
            history_search::Action::Pass
        ) {
            redraw = true;
            continue;
        }
        let mut key = match event {
            Event::Mouse(mouse) => {
                redraw |=
                    view.mouse_event(attached, terminal.mouse(), mouse, &mut layout, size.1)?;
                continue;
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            Event::Paste(text) => {
                view.chat.chord.cancel();
                view.draft.insert_paste(&text);
                redraw = true;
                continue;
            }
            _ => continue,
        };
        redraw = true;
        let context = if view.approval.is_none() {
            if view.diff_region.is_some() {
                KeyContext::ChatAndDiff
            } else {
                KeyContext::ChatAndScroll
            }
        } else {
            KeyContext::KillAgents
        };
        let (binding, notice) = view.chat.accept_in(key, context);
        if let Some(notice) = notice {
            view.notice = notice;
        }
        if binding == ChatKey::CycleDiffBase {
            view.diff_panel.cycle();
            continue;
        }
        if view.approval.is_none()
            && key.code == KeyCode::Esc
            && key.modifiers.is_empty()
            && view.preview_request.take().is_some()
        {
            view.diff_panel.close_file();
            continue;
        }
        if (binding == ChatKey::Pass || view.diff_panel.picking())
            && view.approval.is_none()
            && view
                .diff_region
                .is_some_and(|(_, _, height)| view.diff_panel.key(key, height))
        {
            continue;
        }
        if binding == ChatKey::KillAgents {
            if key.kind == KeyEventKind::Press {
                match attached.kill_agents() {
                    Ok(id) => view.kill_agents_request = Some(id),
                    Err(error) => view.notice = error.to_string(),
                }
            }
            continue;
        }
        if binding == ChatKey::Redraw {
            continue;
        }
        if let ChatKey::Scroll(action) = binding
            && view.scroll_binding(action)?
        {
            continue;
        }
        if matches!(binding, ChatKey::Waiting | ChatKey::Canceled) {
            exit_key = None;
            continue;
        }
        match view.selection.key(key, &mut io::stderr().lock(), false)? {
            crate::tui::mouse::SelectionKey::Ignored => (),
            crate::tui::mouse::SelectionKey::Handled => {
                view.chat.chord.cancel();
                continue;
            }
            crate::tui::mouse::SelectionKey::Scroll(delta) => {
                view.chat.chord.cancel();
                view.scroll.action = ScrollAction::Move(delta);
                continue;
            }
        }
        if view.approval.is_none() && binding == ChatKey::Pass {
            match view.draft.vim_key(key, &layout) {
                VimKey::Pass(mapped) => key = mapped,
                VimKey::Search => {
                    if let Some(cwd) = &cwd {
                        view.draft.search_history(cwd, true);
                    }
                    continue;
                }
                VimKey::Error(message) => {
                    view.notice = message.to_owned();
                    continue;
                }
                VimKey::Handled => continue,
            }
        }
        let empty = view.draft.text().is_empty();
        let previous_exit = exit_key.take();
        let mut explicit_submit = false;
        let mut send_now = false;
        let mut bound_command = None;
        if view.approval.is_none() {
            match binding {
                ChatKey::HistorySearch => {
                    if let Some(cwd) = &cwd {
                        view.draft.search_history(cwd, true);
                    }
                    continue;
                }
                ChatKey::PasteImage => {
                    if key.kind == KeyEventKind::Press {
                        view.notice = view.draft.paste_image().unwrap_or_default();
                    }
                    continue;
                }
                ChatKey::ExternalEditor => {
                    let draft = view.draft.text().iter().collect::<String>();
                    let result = terminal.suspend(|| {
                        let reply = if settings.external_editor_context() {
                            attached
                                .saved()?
                                .and_then(|saved| crate::tui::copy::response(&saved.messages, 0))
                        } else {
                            None
                        };
                        crate::tui::editor::edit_draft_with_reference(&draft, reply.as_deref())
                    })?;
                    match result {
                        Ok(draft) => {
                            view.draft.apply_external_edit(&draft);
                            view.notice.clear();
                        }
                        Err(error) => view.notice = error.to_string(),
                    }
                    continue;
                }
                ChatKey::Stash => {
                    match view.draft.toggle_stash(Some(attached.stash_job())) {
                        Ok(Some(notice)) => view.notice = notice.to_owned(),
                        Ok(None) => (),
                        Err(error) => view.notice = error.to_string(),
                    }
                    continue;
                }
                ChatKey::Command(command) => {
                    bound_command = Some(command);
                    key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
                }
                ChatKey::QueueSubmit | ChatKey::SendNow => {
                    explicit_submit = true;
                    send_now = binding == ChatKey::SendNow;
                    key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
                }
                binding => {
                    explicit_submit = binding == ChatKey::Submit;
                    key = crate::tui::chat_edit_event(&mut view.draft, key, binding);
                }
            }
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Left if empty && key.modifiers.is_empty() => return Ok(true),
            KeyCode::Char('z') if control => return Ok(false),
            KeyCode::Char('c') if control && matches!(status, "Running" | "Needs input") => {
                attached.interrupt()?;
                view.notice = "Interrupt requested.".to_owned();
            }
            KeyCode::Char('c') if control && empty => {
                let now = Instant::now();
                if previous_exit.is_some_and(|at| now.duration_since(at) < Duration::from_secs(2)) {
                    return Ok(true);
                }
                exit_key = Some(now);
                view.notice = "Press again to return to agents.".to_owned();
            }
            KeyCode::PageUp | KeyCode::PageDown if view.approval.is_some() => {
                let page = usize::from((size.1.saturating_sub(4) / 2).max(1));
                view.approval_scroll = if key.code == KeyCode::PageUp {
                    view.approval_scroll.saturating_sub(page)
                } else {
                    view.approval_scroll.saturating_add(page)
                };
            }
            KeyCode::PageUp => {
                view.scroll.action =
                    ScrollAction::Move(-(view.output_height.div_ceil(2).max(1) as isize));
            }
            KeyCode::PageDown => {
                view.scroll.action =
                    ScrollAction::Move(view.output_height.div_ceil(2).max(1) as isize);
            }
            KeyCode::Home if control => view.scroll.action = ScrollAction::Start,
            KeyCode::End if control => view.scroll.action = ScrollAction::End,
            KeyCode::Up
                if key.modifiers.is_empty()
                    && layout.cursor_row == 0
                    && status == "Running"
                    && view.approval.is_none() =>
            {
                if view.recall_request.is_none() {
                    match attached.recall_queue(empty) {
                        Ok(id) => view.recall_request = Some(id),
                        Err(error) => view.notice = error.to_string(),
                    }
                }
            }
            KeyCode::Enter if view.recall_request.is_some() && view.approval.is_none() => {
                view.notice = "Waiting for the queued input.".to_owned();
            }
            KeyCode::Esc if status == "Running" && view.approval.is_none() => {
                attached.interrupt()?;
                view.notice = "Interrupt requested.".to_owned();
            }
            KeyCode::Esc if !empty => view.draft.clear(),
            KeyCode::Esc if status == "Idle" && view.wakeup_request.is_none() => {
                match attached.cancel_wakeup() {
                    Ok(id) => {
                        view.notice.clear();
                        view.wakeup_request = Some(id);
                    }
                    Err(error) => view.notice = error.to_string(),
                }
            }
            _ if transcript::shortcut(key) && io::stdout().is_terminal() => {
                let result = terminal.suspend(|| {
                    let time_format = view.time_format.clone();
                    let mut saved = attached.transcript_updates();
                    transcript::Transcript::open_attached_view(
                        transcript::View::conversation(
                            settings.verbose_output(verbose).enabled(),
                            settings.copy_on_select(),
                            true,
                        )
                        .with_wheel(&wheel)
                        .with_attached_peer_inbox(attached.stash_job().input_path()),
                        attached.file_links(),
                        || {
                            Ok(saved()?.map(|saved| {
                                transcript::Transcript::from_saved(&saved)
                                    .with_max_prose_width(max_prose_width)
                                    .with_time_format(time_format.clone())
                            }))
                        },
                    )
                })?;
                view.file_link_requests.extend(result?);
            }
            _ => {
                if let Some(result) = view.draft.edit_readline(key) {
                    if let Err(message) = result {
                        view.notice = message.to_owned();
                    }
                    continue;
                }
                if bound_command.is_none()
                    && !explicit_submit
                    && !matches!(edit_key(&mut view.draft, key, &layout), Action::Submit)
                {
                    continue;
                }
                let command_binding = bound_command.is_some();
                let cleanup = if !command_binding && view.approval.is_none() {
                    view.draft.clean_submission(!view.draft.has_images())
                } else {
                    crate::tui::prompt_cleanup::Cleanup::Unchanged
                };
                if !cleanup.ready() {
                    view.notice = cleanup.notice().expect("cleanup notice");
                    continue;
                }
                let draft = (!command_binding).then(|| view.draft.take_queued());
                let input = bound_command
                    .as_deref()
                    .or_else(|| draft.as_ref().map(|draft| draft.text.as_str()))
                    .expect("submitted input");
                let prompt = input.trim();
                let image_draft = draft.as_ref().filter(|draft| draft.has_images());
                let send_now = send_now
                    && (image_draft.is_some() || crate::shell_mode::command(prompt).is_none());
                let command = image_draft.map_or_else(|| split_command(prompt), |_| ("", prompt));
                if let Some(exit) = run_command(
                    command_context,
                    &mut view,
                    attached,
                    &mut terminal,
                    (&mut title, &mut has_tab_title),
                    Submission {
                        command,
                        input,
                        prompt,
                        send_now,
                        command_binding,
                        draft: draft.as_ref(),
                        image_draft,
                        cleanup: &cleanup,
                        state,
                        size,
                    },
                )? {
                    return Ok(exit);
                }
            }
        }
    }
}

fn agent_state(state: AttachmentState, result: Option<bool>) -> AgentState<'static> {
    match state {
        AttachmentState::Running => AgentState::Working("Running background session"),
        AttachmentState::Permission => AgentState::Permission("Background session needs approval"),
        AttachmentState::Question => AgentState::Question("Background session needs an answer"),
        AttachmentState::Done => AgentState::Done("Background session completed"),
        AttachmentState::Error => AgentState::Error("Background session failed"),
        AttachmentState::Idle => match result {
            Some(false) => AgentState::Done("Background turn completed"),
            Some(true) => AgentState::Error("Background turn failed"),
            None => AgentState::Idle,
        },
        AttachmentState::Stopped => AgentState::Idle,
    }
}
