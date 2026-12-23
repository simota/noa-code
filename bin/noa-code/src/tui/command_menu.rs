use super::command_help::command_help;
use super::commands::COMMANDS;
use super::editor::Editor;
use super::mentions::directory_completions;
use super::prompt_keys::PromptMode;
use crate::settings::DirectorySettings;
use std::path::Path;

pub(super) fn completion_commands<'a>(
    editor: &Editor,
    skills: &'a [String],
    mcp: Option<&crate::mcp::Connections>,
) -> std::borrow::Cow<'a, [String]> {
    if let Some(mcp) = mcp.filter(|_| editor.text().contains(&'/')) {
        skills
            .iter()
            .cloned()
            .chain(
                mcp.prompt_commands()
                    .into_iter()
                    .chain(mcp.skill_commands().into_iter().map(|(name, _)| name))
                    .map(|name| format!("/{name}")),
            )
            .collect::<Vec<_>>()
            .into()
    } else {
        skills.into()
    }
}

pub(super) fn matching_commands(
    editor: &Editor,
    mode: PromptMode,
    extra: &[String],
    cwd: Option<&Path>,
    directories: Option<&DirectorySettings>,
    advisor_enabled: bool,
) -> Vec<String> {
    if mode == PromptMode::Reply {
        return match cwd.filter(|_| editor.at_end()) {
            Some(cwd) => directory_completions(cwd, &editor.text().iter().collect::<String>()),
            None => Vec::new(),
        };
    }
    if editor.at_end() && editor.text().first() == Some(&'!') {
        let draft: String = editor.text().iter().collect();
        if let Some(cwd) = cwd
            && draft.contains('/')
        {
            let shell_cwd = directories
                .and_then(DirectorySettings::shell_directory)
                .filter(|directory| directory.is_dir());
            let paths =
                crate::shell_mode::path_completions(&draft, shell_cwd.as_deref().unwrap_or(cwd));
            if !paths.is_empty() {
                return paths;
            }
        }
        let prefix = draft[1..].trim_start();
        let mut matches = Vec::new();
        for command in editor.shell_commands(cwd) {
            if command.starts_with(prefix) {
                let candidate = format!("! {command}");
                if !matches.contains(&candidate) {
                    matches.push(candidate);
                }
            }
            if matches.len() == 8 {
                break;
            }
        }
        return matches;
    }
    if matches!(
        mode,
        PromptMode::TaskWithoutCommands | PromptMode::ContextFullWithoutCommands
    ) || editor.text().first() != Some(&'/')
        || !editor.at_end()
    {
        return Vec::new();
    }
    let draft: String = editor.text().iter().collect();
    if let Some(cwd) = cwd {
        for command in ["/add-dir", "/cd"] {
            if let Some(argument) = draft.strip_prefix(command)
                && argument.starts_with(char::is_whitespace)
            {
                return directory_completions(cwd, argument.trim_start())
                    .into_iter()
                    .map(|path| format!("{command} {path}"))
                    .collect();
            }
        }
    }
    let mut matches: Vec<String> = command_names(extra, advisor_enabled)
        .filter(|command| command.starts_with(&draft))
        .map(str::to_owned)
        .collect();
    if let Some(typed) = crate::setup_wizards::NAMES
        .into_iter()
        .find(|name| *name == draft.trim_end())
        && !matches.iter().any(|command| command == typed)
    {
        matches.push(typed.to_owned());
    }
    rank_commands(&mut matches, &draft);
    matches
}

pub(super) const FREQUENT_COMMANDS: &[&str] = &[
    "/help", "/model", "/status", "/clear", "/resume", "/compact", "/diff", "/review",
];

fn rank_commands(matches: &mut [String], draft: &str) {
    matches.sort_by_key(|name| {
        (
            name != draft,
            FREQUENT_COMMANDS
                .iter()
                .position(|frequent| frequent == name)
                .unwrap_or(FREQUENT_COMMANDS.len()),
        )
    });
}

pub(super) fn command_description(name: &str) -> Option<String> {
    match name {
        "/help" => return Some("Show shortcuts and commands".to_owned()),
        "/plugin" => {
            return Some("Install, manage and validate plugins and marketplaces".to_owned());
        }
        "/sandbox" => return Some("Show and change how Bash commands use the sandbox".to_owned()),
        "/import" => {
            return <crate::import_config::Arguments as clap::CommandFactory>::command()
                .get_about()
                .map(ToString::to_string);
        }
        _ => {}
    }
    let help = command_help(name, true);
    let mut lines = help.lines();
    lines.next().filter(|usage| usage.starts_with('/'))?;
    let description = lines.collect::<Vec<_>>().join(" ");
    (!description.is_empty()).then_some(description)
}

pub(super) fn command_names(extra: &[String], advisor_enabled: bool) -> impl Iterator<Item = &str> {
    COMMANDS
        .iter()
        .copied()
        .filter(|command| !crate::setup_wizards::NAMES.contains(command))
        .chain(extra.iter().map(String::as_str))
        .filter(|command| !matches!(*command, "/doctor" | "/checkup") || crate::doctor::enabled())
        .filter(move |command| advisor_enabled || *command != "/advisor")
}
