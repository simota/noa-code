use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::paths::working_directory;
use crate::run_exit::fail;
use crate::session_picker::{pick_saved_session, pick_session, resume_entries};
use crate::session_resume::{finish_attachment, select_session};
use crate::{background_sessions, managed_sessions, settings};

pub(super) struct ResumeSelectionContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a mut LaunchCli,
    pub(super) cwd: &'a Option<PathBuf>,
    pub(super) explicit_resume: bool,
    pub(super) managed_plugins: &'a settings::managed::PluginPolicy,
    pub(super) resume: Option<Option<PathBuf>>,
    pub(super) store: &'a Option<managed_sessions::Store>,
    pub(super) task: &'a Option<String>,
    pub(super) use_catalog: bool,
}

fn skipped_in_use_notice(skipped: usize) -> Option<String> {
    let skipped = match skipped {
        0 => return None,
        1 => "Your most recent conversation is open in another noa-code process.".to_owned(),
        count => {
            format!("Your {count} most recent conversations are open in other noa-code processes.")
        }
    };
    Some(format!("{skipped}\nContinuing the next most recent one."))
}

pub(super) fn select_resume(
    context: ResumeSelectionContext<'_>,
) -> Result<Option<PathBuf>, ExitCode> {
    let ResumeSelectionContext {
        options,
        cli,
        cwd,
        explicit_resume,
        managed_plugins,
        resume,
        store,
        task,
        use_catalog,
    } = context;
    let LaunchOptions {
        bare,
        ref claude_config,
        ref explicit_settings,
        instruction_sources,
        interactive,
        interactive_terminal,
        mode,
        print,
        restricted,
        rich,
        safe_mode,
        ..
    } = *options;
    let resume = if use_catalog {
        let store = store.as_ref().expect("session catalog is available");
        if matches!(resume, Some(None)) && !interactive {
            return Err(fail("--resume requires a session ID or name in print mode"));
        }
        let dir = match working_directory(cwd.as_deref()) {
            Ok(cwd) => cwd,
            Err(error) => return Err(fail(&format!("bad working directory: {error}"))),
        };
        match resume {
            Some(Some(choice)) => match select_session(store, &dir, &choice) {
                Ok(managed_sessions::Selection::Found(path)) => Some(path),
                Ok(managed_sessions::Selection::Ambiguous(paths)) => {
                    if !interactive_terminal || !io::stderr().is_terminal() || print {
                        return Err(fail(
                            "Several sessions have that name. Specify a session ID.",
                        ));
                    }
                    cli.resume_from_picker = true;
                    let picked = if rich {
                        let name = choice.to_str().expect("session names are UTF-8");
                        pick_session(
                            store,
                            &dir,
                            true,
                            Some((name.trim().to_owned(), paths)),
                            None,
                        )
                    } else {
                        let candidates = resume_entries(paths);
                        if candidates.is_empty() {
                            return Err(fail("The matching sessions could no longer be read."));
                        }
                        pick_saved_session(&candidates, false, true)
                            .map(|index| index.map(|index| candidates[index].path.clone()))
                    };
                    match picked {
                        Ok(Some(path)) => Some(path),
                        Ok(None) => return Err(ExitCode::SUCCESS),
                        Err(error) => return Err(fail(&error.to_string())),
                    }
                }
                Err(error) => {
                    return Err(fail(&format!(
                        "cannot resume {}: {error}",
                        choice.display()
                    )));
                }
            },
            Some(None) => {
                cli.resume_from_picker = true;
                match pick_session(store, &dir, rich, None, None) {
                    Ok(Some(path)) => Some(path),
                    Ok(None) => return Err(ExitCode::SUCCESS),
                    Err(error) => return Err(fail(&error.to_string())),
                }
            }
            None => match store.latest(
                &dir,
                print,
                cli.background_input.is_none(),
                !cli.fork_session,
            ) {
                Ok(Some(managed_sessions::LatestSession::Saved { path, skipped })) => {
                    cli.continue_notice = skipped_in_use_notice(skipped);
                    if !rich && let Some(notice) = cli.continue_notice.take() {
                        eprintln!("{notice}");
                    }
                    Some(path)
                }
                Ok(Some(managed_sessions::LatestSession::RunningHandoff(id))) => {
                    return Err(fail(&format!(
                        "Your most recent conversation is running in the background ({id}). Run `noa-code attach {id}` to open it or `noa-code --resume` to choose another session."
                    )));
                }
                Ok(None) => None,
                Err(error) => {
                    return Err(fail(&format!("cannot find the latest session: {error}")));
                }
            },
        }
    } else {
        resume.flatten()
    };
    if explicit_resume
        && !cli.fork_session
        && cli.background_input.is_none()
        && let Some(path) = &resume
    {
        let restriction = if cli.resume_launch_options || bare || safe_mode || restricted {
            Some("Launch options cannot be applied to this running session.")
        } else if !io::stdin().is_terminal()
            || !io::stdout().is_terminal()
            || !io::stderr().is_terminal()
        {
            Some("Opening it requires terminal input and output.")
        } else {
            None
        };
        match background_sessions::attach_running_conversation(
            path,
            task.as_deref(),
            restriction,
            cli.verbose,
            |cwd| {
                settings::Settings::load_for_launch(
                    cwd,
                    claude_config.as_deref(),
                    instruction_sources,
                    explicit_settings.clone(),
                    managed_plugins.clone(),
                    mode,
                )
            },
        ) {
            Ok(Some(outcome)) => {
                return Err(finish_attachment(outcome, cli.verbose, mode)
                    .map_or_else(|error| fail(&error.to_string()), |()| ExitCode::SUCCESS));
            }
            Ok(None) => {}
            Err(error) => return Err(fail(&error.to_string())),
        }
    }
    Ok(resume)
}
