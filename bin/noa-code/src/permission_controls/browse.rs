use std::io::{self, Write};
use std::path::Path;

use noa_code_tools::{
    ClaudePermissionMode, ContextFiles, ListedPermissionRule, PermissionDestination,
    PermissionRuleSource, RuleBehavior,
};
use serde_json::json;

use super::dialog::select_item;
use super::mode::display_mode_change;
use super::rows::MenuAction;
use super::{Controls, MODES};
use crate::settings::{DirectorySettings, WheelPreferences};
use crate::tui;
use crate::tui::permission_panel::{Menu, Tab};

impl Controls {
    pub(super) fn browse(
        &self,
        cwd: &Path,
        (context, directories): (&ContextFiles, &DirectorySettings),
        wheel: &WheelPreferences,
    ) -> io::Result<Option<String>> {
        let mut menu = Menu::new("Permissions", &Tab::LABELS, Tab::Allow.index());
        loop {
            let rows = self.menu_rows(cwd, context);
            let labels = rows
                .each_ref()
                .map(|rows| rows.iter().map(|row| row.label.as_str()).collect());
            let managed = if self.rules.only_managed_permission_rules() {
                " · Managed rules"
            } else {
                ""
            };
            let subtitle = format!("Permission mode  {}{managed}", self.name());
            let Some((tab, index)) = menu.read(&subtitle, &labels, wheel)? else {
                return Ok(None);
            };
            let row = &rows[tab][index];
            match &row.action {
                MenuAction::Details => {
                    tui::transcript::Transcript::open_report("Permission details", &row.label)?
                }
                MenuAction::AddRule(behavior) => self.add_rule(cwd, *behavior)?,
                MenuAction::RemoveRule(rule) => self.remove_rule(rule, &row.label)?,
                MenuAction::AddDirectory => {
                    println!("Add directory · Enter a working directory path");
                    io::stdout().flush()?;
                    if let Some(path) = tui::read_directory(cwd)?
                        && !path.trim().is_empty()
                    {
                        tui::add_directory(cwd, context, directories, path.trim(), true)?;
                    }
                }
                MenuAction::RemoveDirectory(path) => {
                    let title = format!(
                        "Remove directory from this session?\n{}",
                        tui::safe_text(&path.to_string_lossy())
                    );
                    if select_item(&title, &["Cancel", "Remove directory"], true)? == Some(1)
                        && let Err(error) = directories.remove_workspace_directory(context, path)
                    {
                        tui::transcript::Transcript::open_report(
                            "Cannot reload workspace instructions",
                            &error,
                        )?;
                    }
                }
                MenuAction::InspectDenial { session, number } => {
                    if let Some(entry) = self
                        .recent_auto_denials()
                        .filter(|(current, _)| current == session)
                        .and_then(|(_, entries)| {
                            entries.into_iter().find(|entry| entry.number == *number)
                        })
                    {
                        if let Some(retry) = self.inspect_denial(session, &entry, true)? {
                            return Ok(Some(retry));
                        }
                    } else {
                        tui::transcript::Transcript::open_report(
                            "Recently blocked",
                            "That operation is no longer available.",
                        )?;
                    }
                }
                MenuAction::AutoMode => {
                    if let Some(auto) = &self.auto_mode {
                        match self.validate(ClaudePermissionMode::Auto) {
                            Ok(()) => auto.dialog("", true)?,
                            Err(_) => auto.show(),
                        }
                    }
                }
                MenuAction::ChangeMode => {
                    let modes: Vec<_> = MODES
                        .into_iter()
                        .filter(|mode| self.validate(*mode).is_ok())
                        .collect();
                    let labels: Vec<_> = modes.iter().map(|mode| mode.name()).collect();
                    if let Some(index) = select_item("Change permission mode", &labels, true)? {
                        display_mode_change(self.set(modes[index]));
                    }
                }
            }
        }
    }

    fn remove_rule(&self, rule: &ListedPermissionRule, label: &str) -> io::Result<()> {
        let title = format!(
            "Delete {} rule?\n{}",
            rule.behavior.name(),
            tui::safe_text(label)
        );
        if select_item(&title, &["Cancel", "Delete rule"], true)? != Some(1) {
            return Ok(());
        }
        let result = match &rule.source {
            PermissionRuleSource::Settings(path) => self
                .files
                .remove_rule(&self.rules, path, rule.behavior, &rule.text)
                .map_err(|error| error.to_string()),
            PermissionRuleSource::Session => {
                self.rules.remove_session_rule(rule.behavior, &rule.text)
            }
            _ => unreachable!("editable permission rule"),
        };
        match result {
            Ok(()) => self.update_prompt(),
            Err(error) => {
                tui::transcript::Transcript::open_report("Cannot delete permission rule", &error)?;
            }
        }
        Ok(())
    }

    fn add_rule(&self, cwd: &Path, behavior: RuleBehavior) -> io::Result<()> {
        let destinations = self.files.rule_destinations();
        if self.rules.only_managed_permission_rules() || destinations.is_empty() {
            return Ok(());
        }
        print!("Add {} permission rule (Enter cancels): ", behavior.name());
        io::stdout().flush()?;
        let Some(text) = crate::terminal_reply(&io::stdin(), true)? else {
            return Ok(());
        };
        let text = text.trim();
        if text.is_empty() {
            return Ok(());
        }
        let (tool, content) = if let Some((tool, tail)) = text.split_once('(') {
            let Some(content) = tail.strip_suffix(')') else {
                return tui::transcript::Transcript::open_report(
                    "Invalid permission rule",
                    "Expected Tool or Tool(specifier).",
                );
            };
            (tool.trim(), Some(content))
        } else {
            (text, None)
        };
        let labels: Vec<_> = destinations.iter().map(|(_, label)| *label).collect();
        let title = format!("Save {} rule {} in…", behavior.name(), tui::safe_text(text));
        let Some(index) = select_item(&title, &labels, true)? else {
            return Ok(());
        };
        let destination = match destinations[index].0 {
            PermissionDestination::UserSettings => "userSettings",
            PermissionDestination::ProjectSettings => "projectSettings",
            PermissionDestination::LocalSettings => "localSettings",
            PermissionDestination::Session => unreachable!("persistent rule destination"),
        };
        let updates = json!([{
            "type": "addRules",
            "behavior": behavior.name(),
            "destination": destination,
            "rules": [{"toolName": tool, "ruleContent": content}]
        }]);
        if let Err(error) = self
            .validate_sdk_updates(cwd, &updates)
            .and_then(|()| self.apply_sdk_updates(cwd, &updates))
        {
            return tui::transcript::Transcript::open_report("Cannot save permission rule", &error);
        }
        Ok(())
    }
}
