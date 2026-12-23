use std::io::{self, IsTerminal};
use std::process::ExitCode;

use super::arguments::{LaunchArguments, LaunchOptions};
use super::options::LaunchCli;
use crate::prompt_input::{read_print_input, read_prompt_input};
use crate::run_exit::fail;
use crate::tui;

pub(super) struct InitialPrompt {
    pub(super) piped: Option<String>,
    pub(super) terminal_argument: bool,
    pub(super) positional: Option<String>,
    pub(super) initial_draft: Option<String>,
}

pub(super) async fn read_initial_prompt(
    options: &LaunchOptions,
    arguments: &mut LaunchArguments,
    cli: &LaunchCli,
) -> Result<InitialPrompt, ExitCode> {
    let LaunchOptions {
        print,
        streamed_input,
        interactive,
        slash_commands,
        interactive_terminal,
        ..
    } = *options;
    let piped = if print
        && !cli.init_only
        && !streamed_input
        && arguments.task_file.is_none()
        && !io::stdin().is_terminal()
    {
        match read_prompt_input(|| read_print_input(io::stdin().lock()))
            .await
            .and_then(|result| result)
        {
            Ok(input) => input,
            Err(error) => return Err(fail(&error.to_string())),
        }
    } else {
        None
    };
    let positional_prompt = arguments.task_file.is_none();
    let terminal_argument = interactive && !print && positional_prompt;
    let mut positional = match (cli.init_only, arguments.task_file.take()) {
        (true, _) => None,
        (false, None) => arguments.task.take(),
        (false, Some(path)) => match if path.as_os_str() == "-" {
            read_prompt_input(|| io::read_to_string(io::stdin()))
                .await
                .and_then(|result| result)
        } else if print {
            let task_path = path.clone();
            read_prompt_input(move || std::fs::read_to_string(task_path))
                .await
                .and_then(|result| result)
        } else {
            std::fs::read_to_string(&path)
        } {
            Ok(task) if !task.trim().is_empty() => Some(task),
            Ok(_) => return Err(fail("task file is empty")),
            Err(e) => return Err(fail(&format!("cannot read {}: {e}", path.display()))),
        },
    };
    let mut initial_draft = None;
    if positional_prompt && let Some(text) = positional.as_mut() {
        use tui::prompt_cleanup::Cleanup;
        let cleanup = tui::prompt_cleanup::clean(text, slash_commands);
        if let Some(notice) = cleanup.notice() {
            eprintln!("{notice}");
        }
        match cleanup {
            Cleanup::Review(_) if interactive_terminal => initial_draft = positional.take(),
            Cleanup::Review(_) => {
                return Err(fail(
                    "Re-enter the cleaned command in an interactive prompt.",
                ));
            }
            Cleanup::Empty(_) if interactive_terminal || piped.is_some() => positional = None,
            Cleanup::Empty(_) => return Err(ExitCode::SUCCESS),
            Cleanup::Unchanged | Cleanup::Send(_) => {}
        }
    }
    if cli.rewind_files.is_some() && piped.is_some() {
        return Err(fail(
            "--rewind-files is a standalone operation and cannot be used with a prompt",
        ));
    }
    if options.explorer
        && let Some(task) = positional.as_deref()
    {
        noa_code_noa::set_worker_task(task);
    }
    Ok(InitialPrompt {
        piped,
        terminal_argument,
        positional,
        initial_draft,
    })
}
