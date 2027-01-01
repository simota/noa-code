use super::*;
use crate::tui::RECALL_LIMIT_NOTICE;

struct WorkWake(tokio::sync::Notify);

impl Wake for WorkWake {
    fn wake(self: Arc<Self>) {
        self.0.notify_one();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.notify_one();
    }
}

pub(super) fn show_result(transcript: Option<&Live>, heading: &str, text: &str) -> io::Result<()> {
    let command = heading.starts_with('/');
    if let Some(transcript) = transcript {
        if command {
            transcript.command_result(heading, text);
        } else {
            transcript.notice(heading, text, transcript::Tone::Info);
        }
    }
    let text = crate::tui::safe_text(text);
    let mut out = io::stdout().lock();
    if screen_reader::enabled() || !out.is_terminal() {
        return write!(out, "{}\r\n", text.replace('\n', "\r\n"));
    }
    let width = render::columns().saturating_sub(1).max(1);
    let rows = if command {
        command_result::result_rows(heading, &text, width)
    } else {
        command_result::body_rows(&text, width)
    };
    for row in rows {
        write!(out, "{}\r\n", render::styled(&row, colors_enabled()))?;
    }
    out.flush()
}

fn run_command<T>(
    mode: &mut Option<InputMode>,
    transcript: Option<&Live>,
    command: &str,
    run: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    if screen_reader::enabled() || !io::stdout().is_terminal() {
        return run();
    }
    execute!(io::stdout(), EndSynchronizedUpdate)?;
    drop(mode.take());
    let output = CommandOutput::start()?;
    command_output::begin_input(command);
    let result = run();
    if let Some(text) = command_output::take()
        && let Some(transcript) = transcript
    {
        transcript.command_result(command, &text);
    }
    command_output::begin_input("");
    drop(output);
    *mode = Some(InputMode::enter_draft(false)?);
    result
}

pub async fn while_working<F: Future>(
    composer: Option<&mut Composer>,
    transcript: Option<&Live>,
    work: F,
) -> io::Result<F::Output> {
    while_working_with_side(composer, None, work, None, None, transcript, None).await
}

pub async fn while_working_with_side<F: Future>(
    composer: Option<&mut Composer>,
    response_line: Option<&ResponseLine>,
    work: F,
    mut side: Option<side_questions::Work<'_>>,
    mut model_controls: Option<&mut model_controls::Working<'_, '_>>,
    transcript: Option<&Live>,
    background_shell: Option<&BackgroundKey>,
) -> io::Result<F::Output> {
    let Some(composer) = composer else {
        return Ok(work.await);
    };
    let mut mode = Some(InputMode::enter_draft(false)?);
    if mode.as_ref().is_some_and(|mode| mode.restore) {
        event::recover_input_typed_before_raw_mode()?;
    }
    let started = Instant::now();
    let start_verb = composer.renderer.start_working_verb();
    composer.renderer.start_working_tips();
    let working_status = composer.working_status.take();
    let working_context = composer.working_context.take();
    let can_steer = composer.turn_inputs().is_some();
    let mut work = std::pin::pin!(work);
    let wake = Arc::new(WorkWake(tokio::sync::Notify::new()));
    let waker = Waker::from(wake.clone());
    composer.editor.bind_history_directory(&composer.cwd);
    let file_suggestion = composer.directories.file_suggestion();
    let mut input = WorkingInput {
        selection: Default::default(),
        response_line,
        background_shell,
        directories: &composer.directories,
        skills: &composer.skills,
        mcp: &composer.mcp,
        workspace: EditorWorkspace {
            cwd: &composer.cwd,
            ide: composer
                .ide
                .as_ref()
                .filter(|_| composer.teammate.is_none()),
            permissions: composer
                .permission_controls
                .as_ref()
                .map(permission_controls::Controls::rules),
            launch_roots: &composer.launch_roots,
            respect_gitignore: composer.renderer.file_mentions_respect_gitignore(),
            external_editor_reference: None,
            file_suggestion: file_suggestion.as_deref(),
        },
        teammates: composer.teammate.is_none().then_some(&composer.background),
        skill_commands: composer.skill_completions(),
        slash_commands: composer.slash_commands,
        advisor_enabled: composer.advisor_enabled,
        session_color: composer.session_color,
        has_permission_controls: composer.permission_controls.is_some(),
        has_model_controls: model_controls.is_some(),
        fast_cooldown: model_controls
            .as_ref()
            .and_then(|model| model.fast_cooldown()),
        transcript,
        agents_shortcut: composer.slash_commands && composer.left_arrow_opens_agents,
        checklist: composer.background.checklist(),
        drawn_activity: std::cell::RefCell::new(None),
        pending_inputs: &composer.pending_inputs,
        chat: ChatInput::default(),
        dismissed: Dismissed::default(),
        shortcut_notice: None,
        recall_limited: false,
        submission_notice: None,
        goal_seconds: None,
        verb: String::new(),
        tip: None,
        repaint: false,
    };
    let mut inventory_update = std::pin::pin!(composer.mcp.inventory_changed());
    let mut matches = input.find_matches(&composer.editor);
    let mut result = None;
    let mut usage_activity: Option<BoxFuture<'static, String>> = None;
    let mut usage_limits: Option<BoxFuture<'static, String>> = None;
    let mut thinking = None;
    let mut panel: Option<WorkingPanel> = None;
    let mut diff_dialog: Option<crate::tui::diff_panel::Dialog> = None;
    loop {
        let mut fullscreen_kept = false;
        if !dialog_active() {
            let only_input = panel.is_none()
                && diff_dialog.is_none()
                && side
                    .as_ref()
                    .is_none_or(|side| !side.is_pending() && !side.panel_open())
                && usage_activity.is_none()
                && usage_limits.is_none();
            if only_input {
                fullscreen_kept = input.pause_for_work()?;
            } else {
                input.suspend()?;
            }
            if let Some(panel) = &mut panel {
                panel.view.suspend();
            }
            if let Some(dialog) = &mut diff_dialog {
                dialog.suspend();
            }
            if let Some(side) = &mut side
                && (result.is_none() || side.is_pending())
            {
                side.suspend_panel();
            }
        }
        let cx = &mut Context::from_waker(&waker);
        if inventory_update.as_mut().poll(cx).is_ready() {
            inventory_update
                .as_mut()
                .set(composer.mcp.inventory_changed());
            matches = input.find_matches(&composer.editor);
        }
        if result.is_none() {
            let discarded = (fullscreen_kept && !dialog_requested())
                .then(output_capture::DiscardedOutput::start)
                .transpose()?;
            let polled = work.as_mut().poll(cx);
            drop(discarded);
            if let Poll::Ready(ready) = polled {
                result = Some(ready);
            }
        }
        if composer.exit_requested
            && let Some(result) = result.take()
        {
            return Ok(result);
        }
        if dialog_active() || composer.exit_requested {
            tokio::select! {
                _ = wake.0.notified() => {},
                _ = tokio::time::sleep(Duration::from_millis(25)) => {},
            }
            continue;
        }
        for pending in [&mut usage_activity, &mut usage_limits] {
            if let Some(details) = pending
                && let Poll::Ready(report) = details.as_mut().poll(cx)
            {
                *pending = None;
                if !report.is_empty() {
                    show_result(transcript, "Usage", &report)?;
                }
            }
        }
        for sent in std::mem::take(&mut composer.pending_inputs.lock().sent) {
            composer.editor.remember(sent);
        }
        if let Some(side) = &mut side {
            side.poll(cx)?;
        }
        if usage_activity.is_none()
            && usage_limits.is_none()
            && panel.is_none()
            && diff_dialog.is_none()
            && thinking.is_none()
            && side
                .as_ref()
                .is_none_or(|side| !side.is_pending() && !side.panel_open())
            && let Some(result) = result.take()
        {
            return Ok(result);
        }
        let mut redraw = true;
        loop {
            let visible = thinking.is_none()
                && panel.is_none()
                && diff_dialog.is_none()
                && side.as_ref().is_none_or(|side| !side.panel_open());
            if visible {
                composer.maybe_open_diff();
                composer.renderer.advance_working_tip(started.elapsed());
            }
            let permission_mode = composer.permissions_name();
            let command =
                working_status
                    .as_ref()
                    .filter(|_| visible)
                    .map(|status| status_command::Frame {
                        runner: &composer.status_command,
                        directories: &composer.directories,
                        cwd: &composer.cwd,
                        input: status.input(&composer.directories),
                        permission_mode,
                        native_worktree: status.native_worktree.as_deref(),
                        timer: status.timer,
                        rate_limits: status.rate_limits.as_ref(),
                    });
            let teammate = composer.selected_teammate_transcript().cloned();
            let footer = WorkingFooter {
                transcript,
                teammate: teammate.as_ref(),
                permission_mode,
                diff_panel: &composer.diff_panel,
                focus: composer.focused(),
                fullscreen: composer
                    .renderer
                    .fullscreen()
                    .then_some(&composer.fullscreen_scroll),
                auto_scroll: composer.renderer.auto_scroll(),
                copy_on_select: composer.renderer.copy_on_select(),
                verbose: composer.verbose_output.enabled(),
                wheel: &composer.renderer.wheel,
                verb: composer
                    .renderer
                    .working_verb(start_verb, started.elapsed()),
                tip: composer.renderer.working_tip().filter(|_| visible),
                queued: if visible && composer.fullscreen() {
                    composer.pending_inputs.lock().previews()
                } else {
                    Vec::new()
                },
                footer_links: composer.footer_links.as_ref().filter(|_| visible),
                goal_seconds: composer
                    .goal_started_at
                    .filter(|_| {
                        visible
                            && !composer
                                .goal_turn
                                .as_ref()
                                .is_some_and(crate::goal::TurnControl::clear_requested)
                    })
                    .map(|started| started.elapsed().as_secs()),
                command,
                branch: crate::tui::status::BranchFooter::new(
                    composer.branch_footer.as_deref(),
                    &composer.cwd,
                    composer.permission_controls.as_ref().filter(|_| visible),
                    &composer.background,
                ),
            };
            if let Some(dialog) = &mut diff_dialog {
                if redraw {
                    dialog.draw()?;
                    redraw = false;
                }
                if event::poll(Duration::ZERO)? {
                    match dialog.read()? {
                        crate::tui::diff_panel::DialogAction::Keep => {}
                        crate::tui::diff_panel::DialogAction::Close => {
                            diff_dialog = None;
                            break;
                        }
                        crate::tui::diff_panel::DialogAction::Attach(diff) => {
                            diff_dialog = None;
                            show_result(
                                transcript,
                                "Diff",
                                &format!("Next prompt includes the diff for {}", diff.path),
                            )?;
                            composer.diff_panel.lock().expect("diff panel").asked = Some(diff);
                            break;
                        }
                    }
                }
            } else if let Some(report_panel) = &mut panel {
                if !report_panel.read(cx, redraw)? {
                    panel = None;
                    break;
                }
                redraw = false;
            } else if let Some(side) = &mut side
                && side.panel_open()
            {
                side.read_panel(redraw)?;
                if !side.panel_open() {
                    break;
                }
                redraw = false;
            } else if let Some(command) = input.edit(
                &mut composer.editor,
                &mut matches,
                side.as_ref(),
                &mut thinking,
                &footer,
            )? {
                input.suspend()?;
                if let Some(notice) = input.submission_notice.take() {
                    show_result(transcript, "Notice", &notice)?;
                }
                let local = match &command {
                    WorkingCommand::Deferred(draft) | WorkingCommand::Queue { draft, .. } => {
                        local_command(
                            composer,
                            draft,
                            transcript,
                            (&working_status, &working_context),
                            model_controls.as_deref(),
                            (&mut usage_activity, &mut usage_limits),
                        )?
                    }
                    _ => Local::Unhandled,
                };
                match (command, &mut side) {
                    (WorkingCommand::KillAgents, _) => {
                        input.shortcut_notice =
                            Some(composer.background.confirm_stop_agents(Instant::now()));
                    }
                    (WorkingCommand::Exit, _) => {
                        composer.exit_requested = true;
                        composer.pending_inputs.lock().drafts.clear();
                        if let Some(interrupt) = active_interrupt() {
                            interrupt.request();
                        }
                    }
                    (WorkingCommand::ToggleAgents, _) => {
                        let message = if matches!(
                            composer.background_request,
                            Some(BackgroundRequest::Agents)
                        ) {
                            composer.background_request = None;
                            "Backgrounding cancelled."
                        } else if !PendingInputs::can_move_with_session(
                            &composer.pending_inputs.lock().drafts,
                            can_steer,
                            composer.slash_commands,
                        ) {
                            crate::tui::CANNOT_OPEN_AGENTS_WITH_QUEUED_INPUT
                        } else {
                            composer.background_request = Some(BackgroundRequest::Agents);
                            if let Some(pause) = &composer.turn_pause {
                                pause.request();
                                "Opening agents before the next model request. Press ← again to cancel."
                            } else {
                                "Opening agents after this turn. Press ← again to cancel."
                            }
                        };
                        show_result(transcript, "Notice", message)?;
                    }
                    (WorkingCommand::Background(command), _) => {
                        composer.background_request = Some(BackgroundRequest::Command(command));
                        let message = if !composer.pending_inputs.lock().drafts.is_empty() {
                            "Moving this session to the background after the queued inputs."
                        } else if let Some(pause) = &composer.turn_pause {
                            pause.request();
                            "Moving this session to the background at the next safe point."
                        } else {
                            "Moving this session to the background after this turn."
                        };
                        show_result(transcript, "Notice", message)?;
                    }
                    (WorkingCommand::AddDirectory(path), _) => {
                        run_command(&mut mode, transcript, &format!("/add-dir {path}"), || {
                            add_directory(
                                &composer.cwd,
                                &composer.skills,
                                &composer.directories,
                                &path,
                                true,
                            )
                        })?;
                    }
                    (WorkingCommand::Ask(question), Some(side)) => side.start(question)?,
                    (WorkingCommand::Cancel, Some(side)) => side.cancel()?,
                    (WorkingCommand::Deferred(draft) | WorkingCommand::Queue { draft, .. }, _)
                        if !matches!(local, Local::Unhandled) =>
                    {
                        match local {
                            Local::Tui => {
                                let (_, argument) = crate::tui::split_command(&draft.text);
                                let focused = composer.focused();
                                input.shortcut_notice =
                                    Some(composer.renderer.command(argument, focused));
                            }
                            Local::Focus => {
                                input.shortcut_notice = if composer.renderer.focus_available() {
                                    match composer.focus_view.toggle() {
                                        Err(error) => {
                                            Some(format!("Cannot save focus preference: {error}"))
                                        }
                                        Ok(()) if !composer.focus_view.enabled() => {
                                            Some("Focus view off.".into())
                                        }
                                        Ok(()) => None,
                                    }
                                } else {
                                    Some(
                                        "/focus requires an interactive fullscreen terminal."
                                            .to_owned(),
                                    )
                                };
                            }
                            Local::Panel(opened) => panel = Some(*opened),
                            Local::Dialog(opened) => diff_dialog = Some(*opened),
                            Local::Notice(notice) => input.shortcut_notice = notice,
                            Local::Handled | Local::Unhandled => {}
                        }
                    }
                    (WorkingCommand::Deferred(mut command), _) => {
                        command.ide_selection.submit(composer.ide.as_ref());
                        composer.pending_inputs.lock().drafts.push_back(command);
                        if let Some(control) = &composer.goal_turn {
                            control.input_queued();
                        }
                    }
                    (
                        WorkingCommand::Queue {
                            mut draft,
                            send_now,
                        },
                        _,
                    ) => {
                        let send_now = send_now
                            && (draft.has_images()
                                || crate::shell_mode::command(&draft.text).is_none());
                        draft.diff = composer.take_prompt_diff(&draft.text);
                        draft.ide_selection.submit(composer.ide.as_ref());
                        let mut queued = composer.pending_inputs.lock();
                        if let Some(first_line) = draft.text.trim().lines().next() {
                            write!(
                                io::stdout(),
                                "Queued: {}\r\n",
                                crate::tui::clip_with_ellipsis(
                                    &crate::tui::safe_text(first_line),
                                    100
                                )
                            )?;
                            queued.drafts.push_back(draft);
                            if let Some(control) = &composer.goal_turn {
                                control.input_queued();
                            }
                        }
                        if send_now && let Some(first) = queued.drafts.front() {
                            let background_allowed = can_steer
                                && !input.directories.has_prompt_hooks()
                                && PendingInputs::joins_running_turn(
                                    first,
                                    composer.slash_commands,
                                );
                            let moved_agents = background_allowed
                                && composer.background.promote_foreground_agents();
                            let moved_shell = background_allowed
                                && input.background_shell.is_some_and(BackgroundKey::request);
                            if !moved_agents
                                && !moved_shell
                                && let Some(interrupt) = active_interrupt()
                            {
                                interrupt.request();
                            }
                        }
                    }
                    (WorkingCommand::RecallQueued(mut recalled), _) => {
                        composer.restore_prompt_diff(&mut recalled);
                        if !recalled.is_empty() {
                            composer.editor.recall_queued(recalled);
                        }
                        input.shortcut_notice = Some(
                            if std::mem::take(&mut input.recall_limited) {
                                RECALL_LIMIT_NOTICE
                            } else {
                                "Queued input returned to the draft."
                            }
                            .into(),
                        );
                        if matches!(composer.background_request, Some(BackgroundRequest::Agents)) {
                            composer.background_request = None;
                        }
                        matches = input.find_matches(&composer.editor);
                    }
                    (WorkingCommand::CyclePermissions, _) => {
                        let controls = composer
                            .permission_controls
                            .as_ref()
                            .expect("active permission controls");
                        let mode = controls.cycle();
                        if composer.fullscreen() {
                            input.shortcut_notice = Some(match mode {
                                Ok(mode) => format!("Permission mode {mode}"),
                                Err(error) => error.to_owned(),
                            });
                        }
                        permission_controls::display_mode_change(mode);
                    }
                    (WorkingCommand::Permission(command), _) => {
                        let controls = composer
                            .permission_controls
                            .as_ref()
                            .expect("active permission controls");
                        let retry = run_command(&mut mode, transcript, &command, || {
                            permission_controls::Command::parse(&command)
                                .expect("recognized permission command")
                                .run(
                                    controls,
                                    &composer.cwd,
                                    (&composer.skills, &composer.directories),
                                    true,
                                    &composer.renderer.wheel,
                                )
                        })?;
                        if let Some(retry) = retry {
                            composer
                                .pending_inputs
                                .lock()
                                .drafts
                                .push_back(QueuedDraft::plain(retry.into_owned()));
                            if let Some(control) = &composer.goal_turn {
                                control.input_queued();
                            }
                        }
                    }
                    (WorkingCommand::Tasks(command), _) => {
                        let report = composer.background.command(
                            background_tasks::Command::parse(&command)
                                .expect("background task command"),
                        );
                        show_result(transcript, &command, &report)?;
                    }
                    (WorkingCommand::ModelSetting(text), _) => {
                        let control = model_controls.as_mut().expect("working model controls");
                        execute!(io::stdout(), EndSynchronizedUpdate)?;
                        drop(mode.take());
                        let command = model_controls::Command::parse(&text).expect("model command");
                        let report = model_controls::drive_turn_during_model_switch(
                            work.as_mut(),
                            &mut result,
                            control.command(command),
                        )
                        .await;
                        mode = Some(InputMode::enter_draft(false)?);
                        (composer.model, composer.fast_cooldown) = control.label();
                        if let Some(status) = &working_status {
                            control.update_status_line(status);
                        }
                        show_result(transcript, &text, &report?)?;
                    }
                    (WorkingCommand::OpenThinking, _) => {
                        let control = model_controls.as_mut().expect("thinking controls");
                        match control.thinking(None) {
                            Ok(current) => thinking = Some(current),
                            Err(reason) => show_result(transcript, "Thinking mode", reason)?,
                        }
                    }
                    (WorkingCommand::SetThinking(enabled), _) => {
                        let control = model_controls.as_mut().expect("thinking controls");
                        thinking = None;
                        let report = control
                            .thinking(Some(enabled))
                            .map(thinking_result)
                            .unwrap_or_else(|reason| reason);
                        if let Some(status) = &working_status {
                            control.update_status_line(status);
                        }
                        show_result(transcript, "Thinking mode", report)?;
                    }
                    (WorkingCommand::CloseThinking, _) => thinking = None,
                    (WorkingCommand::OpenTranscript, _) => {
                        let view = composer.transcript_view();
                        let workspace = input.workspace;
                        let view = if composer.viewing_teammate() {
                            view
                        } else {
                            view.with_link_workspace(
                                workspace.cwd,
                                workspace.permissions,
                                workspace.launch_roots,
                            )
                        };
                        panel = Some(WorkingPanel::new(
                            transcript.expect("transcript data").clone(),
                            view,
                        ));
                    }
                    (WorkingCommand::EditDraft, _) => {
                        execute!(io::stdout(), EndSynchronizedUpdate)?;
                        drop(mode.take());
                        let draft = composer.editor.text().iter().collect::<String>();
                        let teammate = composer.viewing_teammate();
                        let teammate_reference = (teammate
                            && composer.renderer.external_editor_context())
                        .then(|| composer.teammate_editor_reference())
                        .flatten();
                        let reference = if teammate {
                            teammate_reference.as_deref()
                        } else {
                            composer.working_editor_reference.as_deref()
                        };
                        let result =
                            crate::tui::editor::edit_draft_with_reference(&draft, reference);
                        mode = Some(InputMode::enter_draft(false)?);
                        match result {
                            Ok(draft) => {
                                composer.editor.apply_external_edit(&draft);
                                matches = input.find_matches(&composer.editor);
                            }
                            Err(error) => {
                                show_result(transcript, "Editor", &error.to_string())?;
                            }
                        }
                    }
                    (WorkingCommand::Stash, _) => {
                        input.shortcut_notice = match composer.editor.toggle_stash(None) {
                            Ok(notice) => {
                                notice.map(str::to_owned).or(input.shortcut_notice.take())
                            }
                            Err(error) => Some(error.to_string()),
                        };
                        matches = input.find_matches(&composer.editor);
                    }
                    _ => unreachable!("side questions require an active side thread"),
                }
                break;
            }
            tokio::select! {
                _ = wake.0.notified() => break,
                _ = tokio::time::sleep(Duration::from_millis(25)) => {}
            }
        }
    }
}
