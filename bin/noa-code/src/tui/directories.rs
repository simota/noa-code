use super::dialog::{read_dialog, read_terminal_line};
use super::text::safe_text;
use crate::settings::{DirectorySettings, DirectorySource};
use crossterm::execute;
use crossterm::terminal::{self, EndSynchronizedUpdate};
use noa_code_tools::{ContextFiles, PermissionRules};
use std::io::{self, IsTerminal, Write};
use std::path::Path;

pub(crate) fn directory_argument(argument: &str) -> &Path {
    let path = argument
        .strip_prefix('"')
        .and_then(|path| path.strip_suffix('"'))
        .or_else(|| {
            argument
                .strip_prefix('\'')
                .and_then(|path| path.strip_suffix('\''))
        })
        .unwrap_or(argument);
    Path::new(path)
}

pub(crate) const ADD_DIR_HEADLESS: &str = "/add-dir isn't available in this environment.";

pub(crate) fn show_file_notices(directories: &DirectorySettings) {
    for notice in directories.take_file_notices() {
        eprintln!("{}", safe_text(&notice));
    }
}

pub(crate) fn add_directory(
    cwd: &Path,
    context: &ContextFiles,
    directories: &DirectorySettings,
    argument: &str,
    rich: bool,
) -> io::Result<()> {
    let stdin = io::stdin();
    if !stdin.is_terminal() || !io::stderr().is_terminal() {
        println!("{ADD_DIR_HEADLESS}");
        return Ok(());
    }
    if argument.is_empty() {
        println!("Use /add-dir <path>");
        return Ok(());
    }
    let directory = match PermissionRules::directory_target(cwd, directory_argument(argument)) {
        Ok(directory) => directory,
        Err(error) => {
            println!("Cannot add directory {argument:?}: {error}");
            return Ok(());
        }
    };
    if directory == cwd
        || context
            .explicit_workspace_directories()
            .contains(&directory)
    {
        println!("Directory already available: {directory:?}");
        return Ok(());
    }
    let end = if rich && terminal::is_raw_mode_enabled()? {
        "\r\n"
    } else {
        "\n"
    };
    let nested = directory.starts_with(cwd);
    let already_in_workspace = context.is_workspace_directory(&directory);
    let local_settings = directories.local.as_ref();
    if rich {
        execute!(io::stdout(), EndSynchronizedUpdate)?;
    }
    let remember = if !nested {
        let question = format!("Add a working directory for this session at {directory:?}?");
        let reply = if rich {
            print!("{question} Type yes to confirm, or Esc to cancel.{end}");
            if local_settings.is_some() {
                print!("Type remember to save it to local settings.{end}");
            }
            io::stdout().flush()?;
            read_dialog()?
        } else {
            if local_settings.is_some() {
                eprintln!("Type remember to save the directory to local settings.");
            }
            eprint!("{question} Type yes to confirm: ");
            io::stderr().flush()?;
            let mut reply = String::new();
            (read_terminal_line(&stdin, &mut reply)? != 0).then_some(reply)
        };
        match reply.as_deref().map(str::trim) {
            Some(reply) if super::typed_yes(reply) => None,
            Some("remember") if local_settings.is_some() => local_settings,
            _ => {
                print!("Directory addition cancelled.{end}");
                return io::stdout().flush();
            }
        }
    } else {
        None
    };
    let added = context.add_workspace_directory(&directory);
    if matches!(added, Ok(true))
        && let Err(error) =
            directories.refresh_additional_instructions(&context.explicit_workspace_directories())
    {
        print!("Cannot reload directory instructions: {error}{end}");
    }
    match added {
        Ok(true) if nested => {
            print!("Loaded directory for project skills and commands: {directory:?}{end}")
        }
        Ok(true) => {
            print!("Added working directory: {directory:?}{end}");
            if let Err(error) = directories.record_workspace_directory(&directory) {
                print!("Cannot record the working directory for session search: {error}{end}");
            }
            if let Some(local) = remember {
                match local.remember(&directory) {
                    Ok(path) => print!("Saved working directory to {path:?}{end}"),
                    Err(error) => print!("Cannot save working directory: {error}{end}"),
                }
            }
            if !already_in_workspace {
                directories.notify_added(cwd, &directory, DirectorySource::SlashCommand);
            }
        }
        Ok(false) => print!("Directory already available: {directory:?}{end}"),
        Err(error) => print!("Cannot add directory {directory:?}: {error}{end}"),
    }
    io::stdout().flush()
}
