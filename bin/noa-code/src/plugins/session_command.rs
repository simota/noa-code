use std::io::{self, IsTerminal};
use std::path::Path;

use noa_code_agent::InstructionSources;
use noa_code_tools::PermissionRules;
use serde_json::Value;

use super::{Action, git, manage, tag};
use crate::tui;

pub(crate) fn slash_command(prompt: &str) -> Option<&str> {
    let (command, argument) = tui::split_command(prompt);
    matches!(command, "/plugin" | "/plugins" | "/marketplace").then_some(argument)
}

pub(crate) const SESSION_HELP: &str = concat!(
    "Usage: /plugin validate <path>\n",
    "       /plugin list [--enabled|--disabled]\n",
    "       /plugin manage\n",
    "       /plugin configure <plugin>\n",
    "       /plugin tag [path] [--push] [--dry-run] [--force]\n",
    "       /plugin install [plugin] [--marketplace <source>]\n",
    "       /plugin uninstall <plugin>\n",
    "       /plugin enable <plugin>\n",
    "       /plugin disable <plugin>\n",
    "       /plugin marketplace add [source]\n",
    "       /plugin marketplace list\n",
    "       /plugin marketplace update [name]\n",
    "       /plugin marketplace remove [name]",
);

pub(crate) fn direct_git_source(input: &str) -> Result<Option<Value>, String> {
    git::parse_direct(input)
}

pub(crate) enum SessionCommand<'a> {
    Browse,
    Validate(&'a str),
    Configure(&'a str),
    Tag(&'a str),
    List(Option<bool>),
    Edit(SessionEdit<'a>),
    MarketplaceEdit(MarketplaceEdit<'a>),
    Marketplaces,
    Help,
}

#[derive(Clone, Copy)]
pub(crate) enum SessionEdit<'a> {
    Manage,
    Install(Option<&'a str>, Option<&'a Path>),
    Uninstall(&'a str),
    Toggle(Action, &'a str),
}

#[derive(Clone, Copy)]
pub(crate) enum MarketplaceEdit<'a> {
    Open,
    Add(Option<&'a Path>),
    Update(Option<&'a str>),
    Remove(Option<&'a str>),
}

impl<'a> SessionCommand<'a> {
    pub(crate) fn parse(prompt: &'a str) -> Option<Self> {
        let (command, arguments) = tui::split_command(slash_command(prompt)?);
        Some(match command {
            "validate" if !arguments.is_empty() => Self::Validate(arguments),
            "configure" if !arguments.is_empty() => Self::Configure(arguments),
            "tag" => Self::Tag(arguments),
            "manage" if arguments.is_empty() => Self::Edit(SessionEdit::Manage),
            "" => Self::Browse,
            "install" | "i" => {
                let (name, rest) = tui::split_command(arguments);
                if arguments.is_empty() {
                    Self::Edit(SessionEdit::Install(None, None))
                } else if rest.is_empty() {
                    Self::Edit(SessionEdit::Install(Some(name), None))
                } else {
                    let (option, source) = tui::split_command(rest);
                    if option == "--marketplace" && !source.is_empty() {
                        Self::Edit(SessionEdit::Install(Some(name), Some(Path::new(source))))
                    } else {
                        Self::Help
                    }
                }
            }
            "uninstall" | "remove" | "rm" if !arguments.is_empty() => {
                Self::Edit(SessionEdit::Uninstall(arguments))
            }
            "enable" if !arguments.is_empty() => {
                Self::Edit(SessionEdit::Toggle(Action::Enable, arguments))
            }
            "disable" if !arguments.is_empty() => {
                Self::Edit(SessionEdit::Toggle(Action::Disable, arguments))
            }
            "list" | "ls" => {
                let flags = || arguments.split_whitespace();
                let filter = if flags().any(|flag| flag == "--enabled") {
                    Some(true)
                } else if flags().any(|flag| flag == "--disabled") {
                    Some(false)
                } else {
                    None
                };
                Self::List(filter)
            }
            "marketplace" | "market" => {
                let (command, value) = tui::split_command(arguments);
                let value = (!value.is_empty()).then_some(value);
                match command {
                    "" => Self::MarketplaceEdit(MarketplaceEdit::Open),
                    "list" | "ls" => Self::Marketplaces,
                    "add" => Self::MarketplaceEdit(MarketplaceEdit::Add(value.map(Path::new))),
                    "update" => Self::MarketplaceEdit(MarketplaceEdit::Update(value)),
                    "remove" | "rm" => Self::MarketplaceEdit(MarketplaceEdit::Remove(value)),
                    _ => Self::Help,
                }
            }
            _ => Self::Help,
        })
    }
}

pub(crate) async fn session_tag(input: &str, cwd: &Path, rules: &PermissionRules) -> String {
    let Some(options) = tag::Arguments::session(input) else {
        return format!("Usage: {}", tag::SESSION_USAGE);
    };
    if !options.preview_only() && !io::stdin().is_terminal() {
        return "Run plugin tag in a terminal to create or push a release tag.".into();
    }
    let (mut report, result) = options.run(cwd, rules).await;
    if let Err(error) = result {
        report.push_str(&error);
    }
    tui::safe_text(report.trim_end())
}

pub(crate) fn session_marketplaces(
    cwd: &Path,
    config: Option<&Path>,
    sources: InstructionSources,
    rules: &PermissionRules,
) -> Result<String, String> {
    if config.is_none() {
        return Ok("No marketplaces configured.".into());
    }
    let names = manage::Store::new(cwd, config, sources, rules).marketplace_names()?;
    Ok(if names.is_empty() {
        "No marketplaces configured.".into()
    } else {
        format!(
            "Configured marketplaces:\n  {}",
            names
                .iter()
                .map(|name| tui::safe_text(name))
                .collect::<Vec<_>>()
                .join("\n  ")
        )
    })
}
