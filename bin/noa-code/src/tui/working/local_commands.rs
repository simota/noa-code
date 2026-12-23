use super::*;

pub(super) enum Local {
    Unhandled,
    Handled,
    Panel(Box<WorkingPanel>),
    Dialog(Box<crate::tui::diff_panel::Dialog>),
    Notice(Option<String>),
    Tui,
    Focus,
}

type Pending = Option<BoxFuture<'static, String>>;

pub(super) fn local_command(
    composer: &Composer,
    draft: &QueuedDraft,
    transcript: Option<&Live>,
    (working_status, working_context): (
        &Option<status_command::Live>,
        &Option<crate::context_view::Live>,
    ),
    model_controls: Option<&model_controls::Working<'_, '_>>,
    (usage_activity, usage_limits): (&mut Pending, &mut Pending),
) -> io::Result<Local> {
    if !draft.has_images() && composer.slash_commands && draft.text.trim() == "/diff" {
        match composer.toggle_diff_panel() {
            Ok(true) => (),
            Ok(false) => {
                let report = composer.diff_report();
                return Ok(match composer.diff_dialog(&report)? {
                    Some(dialog) => Local::Dialog(Box::new(dialog)),
                    None => {
                        Local::Panel(Box::new(WorkingPanel::report("Workspace changes", &report)))
                    }
                });
            }
            Err(notice) => return Ok(Local::Notice(Some(notice))),
        }
        return Ok(Local::Handled);
    }
    if !draft.has_images()
        && composer.slash_commands
        && crate::tui::split_command(&draft.text).0 == "/scroll-speed"
    {
        let (_, argument) = crate::tui::split_command(&draft.text);
        return Ok(
            match View::scroll_speed(
                &composer.renderer.wheel,
                composer.renderer.fullscreen() || composer.focused(),
                composer.verbose_output.enabled(),
                argument,
            ) {
                Ok(view) => Local::Panel(Box::new(WorkingPanel::new(
                    transcript.cloned().unwrap_or_default(),
                    view,
                ))),
                Err(notice) => Local::Notice(Some(notice.to_owned())),
            },
        );
    }
    if !draft.has_images()
        && composer.slash_commands
        && crate::tui::split_command(&draft.text).0 == "/tui"
    {
        return Ok(Local::Tui);
    }
    if !draft.has_images() && composer.slash_commands && draft.text.trim() == "/focus" {
        return Ok(Local::Focus);
    }
    if !draft.has_images()
        && composer.slash_commands
        && crate::tui::split_command(&draft.text).0 == "/help"
    {
        let (_, topic) = crate::tui::split_command(&draft.text);
        return Ok(Local::Panel(Box::new(WorkingPanel::new(
            Live::help(topic, composer.advisor_enabled),
            View::help(
                topic,
                &composer.skills,
                &composer.mcp,
                composer.advisor_enabled,
            ),
        ))));
    }
    if !draft.has_images()
        && composer.slash_commands
        && let Some(all) = crate::tui::context_command(&draft.text)
        && let (Some(context), Some(model)) = (&working_context, model_controls)
    {
        let report = model.context_report(&context.read().expect("working context"), all);
        if composer.fullscreen() {
            return Ok(Local::Panel(Box::new(WorkingPanel::new(
                Live::report(&report.body),
                View::context(report),
            ))));
        }
        write!(
            io::stdout(),
            "Context usage\r\n{}\r\n{}\r\n",
            report.summary.replace('\n', "\r\n"),
            report.body.trim_end().replace('\n', "\r\n")
        )?;
        return Ok(Local::Handled);
    }
    if !draft.has_images()
        && composer.slash_commands
        && working_status.is_some()
        && crate::usage_view::command(&draft.text).is_some()
    {
        let status = working_status.as_ref().expect("working session usage");
        let command = crate::usage_view::command(&draft.text).expect("usage command");
        let report = status.usage_report();
        let account = if command == "usage" {
            crate::usage_view::AccountUsage::cached(status.rate_limits.as_ref()).report(true)
        } else {
            String::new()
        };
        if composer.fullscreen() {
            let api = (command == "usage")
                .then(|| model_controls.and_then(model_controls::Working::usage_api))
                .flatten();
            return Ok(Local::Panel(Box::new(WorkingPanel::usage(
                command, report, account, api,
            ))));
        }
        if command != "stats" {
            let session =
                crate::usage_view::prepend_account_usage(report.report(command), &account);
            write!(
                io::stdout(),
                "{}\r\n",
                crate::tui::safe_text(&session).replace('\n', "\r\n")
            )?;
        }
        if command != "cost" && usage_activity.is_none() {
            *usage_activity = Some(Box::pin(report.activity()));
        }
        if command == "usage"
            && usage_limits.is_none()
            && let Some(api) = model_controls.and_then(model_controls::Working::usage_api)
        {
            *usage_limits = Some(Box::pin(async move {
                crate::usage_view::AccountUsage::refreshed_report(&api, &account, true).await
            }));
        }
        return Ok(Local::Handled);
    }
    if !draft.has_images()
        && composer.slash_commands
        && working_status.is_some()
        && draft.text.trim() == "/status"
    {
        let status = working_status.as_ref().expect("working session status");
        let cloud = model_controls.and_then(model_controls::Working::connection_status);
        if composer.fullscreen() {
            let body = composer.status_contents(&status.session_summary, cloud.as_ref())?;
            return Ok(Local::Panel(Box::new(WorkingPanel::report(
                "Session status",
                &body,
            ))));
        }
        let width = usize::from(crate::tui::prompt_size().0.saturating_sub(1).max(1));
        let mut report = Vec::new();
        composer.session_summary(
            &mut report,
            width,
            &status.session_summary,
            true,
            cloud.as_ref(),
        )?;
        let report = String::from_utf8(report).expect("session summary text");
        write!(io::stdout(), "{}", report.replace('\n', "\r\n"))?;
        return Ok(Local::Handled);
    }
    if !draft.has_images()
        && let Some(control) = composer.goal_turn.as_ref()
        && matches!(
            crate::goal::command(&draft.text),
            Some(crate::goal::Command::Status)
        )
    {
        super::session::show_result(transcript, "/goal", &control.status())?;
        return Ok(Local::Handled);
    }
    if !draft.has_images()
        && composer
            .goal_turn
            .as_ref()
            .is_some_and(|control| control.accept_clear(&draft.text))
    {
        return Ok(Local::Handled);
    }
    Ok(Local::Unhandled)
}
