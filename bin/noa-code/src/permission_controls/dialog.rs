use std::io::{self, IsTerminal, Write};
use std::path::Path;

use noa_code_tools::{ClaudePermissionMode, ContextFiles};
use serde_json::Value;

use super::mode::display_mode_change;
use super::{Controls, MODES};
use crate::settings::{DirectorySettings, WheelPreferences};
use crate::tui;

impl Controls {
    pub(super) fn dialog(
        &self,
        cwd: &Path,
        workspace: (&ContextFiles, &DirectorySettings),
        argument: &str,
        rich: bool,
        wheel: &WheelPreferences,
    ) -> io::Result<Option<String>> {
        if argument.is_empty() && rich && tui::available() && !tui::screen_reader::enabled() {
            return self.browse(cwd, workspace, wheel);
        }
        let reply;
        let name = if argument.is_empty() {
            println!("Permission mode  {}", self.name());
            if self.rules.only_managed_permission_rules() {
                println!("  Permission rules are managed by your organization.");
            } else {
                let updated = self.files.updated_user_allow_summary();
                if let Some((_, lines)) = &updated {
                    for line in lines {
                        println!("  {line}");
                    }
                }
                for source in &*self.summary {
                    if !updated
                        .as_ref()
                        .is_some_and(|(prefix, _)| source.starts_with(prefix))
                    {
                        println!("  {source}");
                    }
                }
            }
            for source in self
                .files
                .managed_summary()
                .iter()
                .chain(self.tool_summary.iter())
            {
                println!("  {source}");
            }
            for directory in self.rules.additional_directories() {
                println!(
                    "  Additional directory · {}",
                    tui::safe_text(&directory.to_string_lossy())
                );
            }
            let labels = MODES
                .iter()
                .filter(|mode| self.validate(**mode).is_ok())
                .map(|mode| mode.name())
                .collect::<Vec<_>>()
                .join(", ");
            println!("Available modes  {labels}");
            if self.auto_mode.is_some() && self.validate(ClaudePermissionMode::Auto).is_ok() {
                println!("Auto mode rules  auto-mode");
                println!("Recently blocked  recently-blocked");
            }
            if !io::stdin().is_terminal() {
                return Ok(None);
            }
            print!("Choose an option or press Enter to close: ");
            io::stdout().flush()?;
            reply = crate::terminal_reply(&io::stdin(), rich)?;
            reply.as_deref().unwrap_or("").trim()
        } else {
            argument
        };
        if name == "recently-blocked" {
            return self.recently_blocked(rich);
        }
        if let ("auto-mode", argument) = tui::split_command(name) {
            match (
                self.validate(ClaudePermissionMode::Auto),
                self.auto_mode.as_ref(),
            ) {
                (Ok(()), Some(auto)) => auto.dialog(argument, rich)?,
                (Err(reason), _) => println!("{reason}"),
                (_, None) => println!("Auto mode settings are unavailable in this session."),
            }
            return Ok(None);
        }
        if !name.is_empty() {
            match name.parse() {
                Ok(mode) => display_mode_change(self.set(mode)),
                Err(expected) if !rich => display_mode_change(Err(expected)),
                Err(expected) => {
                    println!(
                        "Unknown permission mode {}: {expected}.",
                        tui::safe_text(name)
                    );
                }
            }
        }
        Ok(None)
    }
}

pub(super) fn select_item(title: &str, items: &[&str], rich: bool) -> io::Result<Option<usize>> {
    if rich || tui::screen_reader::enabled() {
        let options: Vec<_> = items.iter().map(|item| (*item, false)).collect();
        return tui::select_menu_item(title, &options, true)
            .map(|choice| choice.map(|(index, _)| index));
    }
    println!("{title}");
    for (index, item) in items.iter().enumerate() {
        println!("  {}. {}", index + 1, tui::safe_text(item));
    }
    print!("Choose a number (Enter cancels): ");
    io::stdout().flush()?;
    Ok(crate::terminal_reply(&io::stdin(), false)?
        .and_then(|reply| reply.trim().parse::<usize>().ok())
        .and_then(|number| number.checked_sub(1))
        .filter(|&index| index < items.len()))
}

pub(super) fn print_json(value: &Value) {
    println!(
        "{}",
        tui::safe_text(&serde_json::to_string_pretty(value).expect("serializable JSON"))
    );
}
