use super::*;

#[derive(Clone, Copy)]
pub(super) struct Launch<'a> {
    pub(super) executable: &'a Path,
    pub(super) cwd: &'a Path,
    pub(super) config: Option<&'a Path>,
    pub(super) mode: crate::settings::LaunchMode,
    pub(super) can_resume: bool,
}

pub(super) struct Submission<'a> {
    pub(super) prompt: &'a str,
    pub(super) payload: &'a str,
    pub(super) command: &'a str,
    pub(super) argument: &'a str,
    pub(super) clipboard: Option<&'a QueuedDraft>,
    pub(super) collapsed: bool,
    pub(super) open_on_dispatch: bool,
    pub(super) row: Option<&'a Row>,
    pub(super) target: &'a Path,
    pub(super) rows: &'a [Row],
    pub(super) current_settings: Option<&'a crate::settings::Settings>,
}

pub(super) enum Submitted<'a> {
    Handled,
    Skip,
    Exit,
    Resume,
    Reply(&'a str),
    Launch(Box<Child<'a>>),
}

pub(super) fn submit<'a>(
    launch: Launch<'_>,
    dispatch: &mut Dispatch,
    view: &mut View,
    submission: Submission<'a>,
) -> io::Result<Submitted<'a>> {
    let Launch {
        executable,
        cwd,
        config,
        mode,
        can_resume,
    } = launch;
    let Submission {
        prompt,
        payload,
        command,
        argument,
        clipboard,
        collapsed,
        open_on_dispatch,
        row,
        target,
        rows,
        current_settings,
    } = submission;
    if view.peek {
        if let Some(row) = row {
            if command == "/rename" && row.field("kind") != "shell" {
                match jobs::rename(row.id(), argument) {
                    Ok(()) => {
                        view.message = "Session renamed.".into();
                        view.draft.clear();
                    }
                    Err(error) => view.message = error.to_string(),
                }
                return Ok(Submitted::Skip);
            }
            let stop = prompt == "/stop" && row.field("kind") != "shell";
            let result = if stop {
                jobs::stop(row.id()).map(|()| true)
            } else {
                let reply = if row.field("kind") == "shell" {
                    prompt
                } else {
                    payload
                };
                jobs::reply(row.id(), reply, clipboard)
            };
            match result {
                Ok(true) => {
                    view.message = if stop {
                        "Session stopped."
                    } else {
                        "Reply sent."
                    }
                    .into();
                    view.draft.replace_text("");
                }
                Ok(false) => return Ok(Submitted::Reply(row.id())),
                Err(error) => view.message = error.to_string(),
            }
        }
    } else if command.eq_ignore_ascii_case("/exit") || command.eq_ignore_ascii_case("/quit") {
        return Ok(Submitted::Exit);
    } else if matches!(command, "/resume" | "/continue") {
        if can_resume && argument.is_empty() {
            return Ok(Submitted::Resume);
        } else {
            view.message = format!("{command} isn't available in agent view here.");
        }
    } else if clipboard.is_none()
        && let Some(script) = prompt.strip_prefix('!')
    {
        let script = script.trim_start();
        if script.is_empty() {
            view.message = "Enter a shell command after !.".into();
        } else {
            let mut command = Command::new(executable);
            command
                .args(["--bg", "--exec"])
                .arg(option("--cwd", target.as_os_str()));
            return Ok(Submitted::Launch(Box::new(Child::launch(
                command,
                script,
                None,
                false,
                false,
                open_on_dispatch,
            ))));
        }
    } else if clipboard.is_none()
        && let Some(message) = dispatch_setting(dispatch, prompt, current_settings)?
    {
        view.message = message;
        view.draft.replace_text("");
    } else if clipboard.is_none()
        && matches!(
            crate::local_print_notice(prompt, false),
            Some(crate::LocalPrintNotice::Unavailable(_))
        )
    {
        view.message = format!("{command} isn't available in agent view.");
    } else {
        let mentioned = match dispatch.directory_mention(cwd, target, prompt, rows, config, mode) {
            Ok(path) => path,
            Err(error) => {
                view.message = error;
                return Ok(Submitted::Skip);
            }
        };
        let mut command = Command::new(executable);
        command.arg("--bg");
        let target = match &mentioned {
            Some((mention, path)) => {
                command.arg(option("--agent-view-dispatch", OsStr::new(mention)));
                path
            }
            None => {
                command.arg("--agent-view-dispatch");
                target
            }
        };
        command.arg(option("--cwd", target.as_os_str()));
        for (flag, enabled) in [
            ("--bare", mode.bare),
            ("--safe-mode", mode.safe),
            ("--restricted", mode.restricted),
        ] {
            if enabled {
                command.arg(flag);
            }
        }
        command.args(dispatch.arguments());
        let name = noa_code_agent::normalize_session_name(prompt.lines().next().unwrap_or(prompt));
        if let Ok(name) = name {
            command.arg(option("--name", OsStr::new(&clip_with_ellipsis(&name, 60))));
        }
        return Ok(Submitted::Launch(Box::new(Child::launch(
            command,
            payload,
            clipboard,
            collapsed || payload.len() > PRELOAD_PROMPT_BYTES,
            dispatch.trust_project_instructions && target == cwd,
            open_on_dispatch,
        ))));
    }
    Ok(Submitted::Handled)
}
