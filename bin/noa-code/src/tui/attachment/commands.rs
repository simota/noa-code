use super::*;
use crate::tui::prompt_cleanup::Cleanup;

#[derive(Clone, Copy)]
pub(super) struct Context<'a> {
    pub(super) settings: &'a crate::settings::Settings,
    pub(super) verbose: bool,
    pub(super) wheel: &'a crate::tui::WheelPreferences,
    pub(super) max_prose_width: Option<usize>,
    pub(super) use_name: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Submission<'a> {
    pub(super) command: (&'a str, &'a str),
    pub(super) input: &'a str,
    pub(super) prompt: &'a str,
    pub(super) send_now: bool,
    pub(super) command_binding: bool,
    pub(super) draft: Option<&'a QueuedDraft>,
    pub(super) image_draft: Option<&'a QueuedDraft>,
    pub(super) cleanup: &'a Cleanup,
    pub(super) state: AttachmentState,
    pub(super) size: (u16, u16),
}

pub(super) fn run_command(
    context: Context<'_>,
    view: &mut View,
    attached: &mut Attachment,
    terminal: &mut Terminal,
    (title, has_tab_title): (&mut String, &mut bool),
    submission: Submission<'_>,
) -> io::Result<Option<bool>> {
    let Context {
        settings,
        verbose,
        wheel,
        max_prose_width,
        use_name,
    } = context;
    let Submission {
        command,
        input,
        send_now,
        command_binding,
        state,
        size,
        ..
    } = submission;
    let status = state.label();
    match command {
        ("/exit" | "/quit", "") => return Ok(Some(true)),
        ("/detach", "") => return Ok(Some(false)),
        ("/resume" | "/continue", argument) if view.approval.is_none() => {
            match resume_report(attached, terminal, argument)? {
                Ok(Some(report)) => view.push_report(&report, Color::Grey),
                Ok(None) => {}
                Err(error) => view.notice = format!("Cannot open session: {error}"),
            }
        }
        ("/diff", "") if view.approval.is_none() => {
            view.toggle_diff(attached, state, size);
        }
        ("/scroll-speed", argument) if view.approval.is_none() => {
            match transcript::View::scroll_speed(
                wheel,
                true,
                settings.verbose_output(verbose).enabled(),
                argument,
            ) {
                Ok(dialog) => {
                    let transcript = attached.saved()?.as_ref().map_or_else(
                        transcript::Transcript::default,
                        transcript::Transcript::from_saved,
                    );
                    view.scroll_speed_panel = Some(transcript::Panel::new(
                        transcript
                            .with_max_prose_width(max_prose_width)
                            .with_time_format(view.time_format.clone()),
                        dialog,
                    ));
                }
                Err(notice) => view.notice = notice.to_owned(),
            }
        }
        ("/tui", argument) if view.approval.is_none() => {
            let message = match argument {
                "" | "fullscreen" => "Terminal renderer: fullscreen",
                "default" | "classic" => "Attached sessions use the fullscreen renderer.",
                _ => "Use /tui [classic|fullscreen].",
            };
            view.push_report(message, Color::Grey);
        }
        ("/focus", "") if view.approval.is_none() => {
            view.focus_content = None;
            view.focus_report = None;
            view.focus_error = None;
            view.scroll = FullscreenScroll::default();
            view.selection = Default::default();
            view.notice = match view.focus.toggle() {
                Err(error) => format!("Cannot save focus preference: {error}"),
                Ok(()) if !view.focus.enabled() => "Focus view off.".to_owned(),
                Ok(()) => String::new(),
            };
        }
        ("/stop", "") => {
            attached.stop()?;
            return Ok(Some(true));
        }
        ("/rename", name) => match attached.rename(name) {
            Ok(name) => {
                view.notice = format!("Session name: {name}");
                if use_name {
                    TerminalTab::set_title(Some(&name));
                    *has_tab_title = true;
                }
                *title = name;
            }
            Err(error) => {
                if !command_binding {
                    view.draft.replace_text(input);
                }
                view.notice = error.to_string();
            }
        },
        ("/model", "") if view.approval.is_none() => {
            if view.model_picker_request.is_none() {
                if !command_binding {
                    view.draft.remember(input.to_owned());
                }
                view.request_model_picker(attached, None);
            }
        }
        ("/status", "") if view.approval.is_none() => {
            if view.status_request.is_none() {
                match attached.session_status() {
                    Ok(id) => view.status_request = Some(id),
                    Err(error) => view.notice = error.to_string(),
                }
            }
        }
        ("/context", argument) if view.approval.is_none() => {
            if view.context_request.is_none() {
                match attached.context_usage() {
                    Ok(id) => view.context_request = Some((id, argument == "all")),
                    Err(error) => view.notice = error.to_string(),
                }
            }
        }
        ("/btw", question) => {
            view.side_question(attached, question);
        }
        ("/export", argument) => {
            let result = export_transcript(attached, terminal, argument)?;
            match result {
                Ok(Some(report)) => view.notice = report,
                Ok(None) => {}
                Err(error) => view.notice = format!("Cannot write transcript: {error}"),
            }
        }
        ("/tasks", "") if view.approval.is_none() && view.open_tasks(attached) => {}
        ("/terminal-setup", "") if view.approval.is_none() => {
            view.push_report(&crate::tui::terminal_setup::report(), Color::Grey);
        }
        ("", "") if !send_now || status != "Running" => (),
        _ => send(view, attached, submission),
    }
    Ok(None)
}

fn resume_report(
    attached: &Attachment,
    terminal: &mut Terminal,
    argument: &str,
) -> io::Result<io::Result<Option<String>>> {
    let choose = || {
        let cwd = attached.stash_job().effective_cwd()?;
        crate::choose_resume_session(
            &cwd,
            (!argument.is_empty()).then(|| std::path::Path::new(argument)),
            true,
            None,
        )
    };
    let selected = if argument.is_empty() {
        terminal.suspend(choose)?
    } else {
        choose()
    };
    Ok(selected.and_then(|path| {
        let Some(path) = path else { return Ok(None) };
        if let Some(target) = crate::background_sessions::running_conversation(&path)? {
            return Ok(Some(crate::attach_command(&target).to_string()));
        }
        let entry = crate::sessions::Entry::read(path)
            .ok_or_else(|| io::Error::other("Cannot read the saved session."))?;
        crate::sessions::resume_command(&entry).map(Some)
    }))
}

fn export_transcript(
    attached: &Attachment,
    terminal: &mut Terminal,
    argument: &str,
) -> io::Result<io::Result<Option<String>>> {
    let export = || {
        attached.saved().and_then(|saved| {
            let Some(saved) = saved.filter(|saved| !saved.messages.is_empty()) else {
                return Ok(Some(crate::tui::export::EMPTY.into()));
            };
            crate::tui::export::run(&saved.config.cwd, argument, true, || {
                crate::sessions::saved_transcript(&saved)
            })
        })
    };
    Ok(if argument.is_empty() {
        terminal.suspend(export)?
    } else {
        export()
    })
}

fn send(view: &mut View, attached: &mut Attachment, submission: Submission<'_>) {
    let Submission {
        input,
        prompt,
        send_now,
        command_binding,
        draft,
        image_draft,
        cleanup,
        state,
        ..
    } = submission;
    let status = state.label();
    let diff = (!command_binding
        && view.approval.is_none()
        && diff_panel::accepts_attachment(prompt, true))
    .then_some(view.diff_panel.asked.as_ref())
    .flatten();
    match attached.submit_content(
        prompt,
        view.approval.as_deref(),
        send_now,
        command_binding,
        diff,
        image_draft,
    ) {
        Ok(()) => {
            if diff.is_some() {
                view.diff_panel.asked = None;
            }
            if view.approval.is_none() {
                view.focus_report = None;
                if !view.follow_disabled {
                    view.scroll.action = ScrollAction::End;
                }
            }
            if !command_binding && view.approval.is_none() && !prompt.is_empty() {
                if let Some(draft) = image_draft {
                    view.draft.remember_draft(draft.clone());
                } else {
                    view.draft.remember(input.to_owned());
                }
            }
            view.notice =
                cleanup
                    .notice()
                    .unwrap_or_else(|| match (status, send_now, command_binding) {
                        ("Running", true, _) => "Send requested.".to_owned(),
                        ("Running", false, false) => "Message queued.".to_owned(),
                        _ => String::new(),
                    });
        }
        Err(error) => {
            if let Some(draft) = &draft {
                view.draft.restore_history(draft);
            }
            view.notice = error.to_string();
        }
    }
}
