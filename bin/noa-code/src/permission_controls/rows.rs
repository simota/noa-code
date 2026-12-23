use std::path::{Path, PathBuf};

use noa_code_tools::{ContextFiles, ListedPermissionRule, PermissionRuleSource, RuleBehavior};

use super::Controls;
use crate::tui::permission_panel::Tab;

pub(super) enum MenuAction {
    Details,
    AddRule(RuleBehavior),
    RemoveRule(ListedPermissionRule),
    AddDirectory,
    RemoveDirectory(PathBuf),
    InspectDenial { session: String, number: u64 },
    AutoMode,
    ChangeMode,
}

pub(super) struct MenuRow {
    pub(super) label: String,
    pub(super) action: MenuAction,
}

impl MenuRow {
    pub(super) fn new(label: impl Into<String>, action: MenuAction) -> Self {
        Self {
            label: label.into(),
            action,
        }
    }
}

impl Controls {
    pub(super) fn menu_rows(&self, cwd: &Path, context: &ContextFiles) -> [Vec<MenuRow>; 6] {
        let mut rows: [Vec<MenuRow>; 6] = std::array::from_fn(|_| Vec::new());
        if let Some((session, entries)) = self.recent_auto_denials() {
            rows[Tab::RecentlyBlocked.index()].extend(entries.into_iter().map(|entry| {
                MenuRow::new(
                    format!(
                        "{} · {}",
                        entry.tool_name,
                        entry.reason.replace(['\n', '\r', '\t'], " ")
                    ),
                    MenuAction::InspectDenial {
                        session: session.clone(),
                        number: entry.number,
                    },
                )
            }));
        }
        self.add_rule_rows(&mut rows);
        if let Some(auto) = &self.auto_mode {
            let policy = auto.settings.auto_mode_policy(None);
            rows[Tab::AutoMode.index()].push(MenuRow::new(
                "View or edit auto mode rules…",
                MenuAction::AutoMode,
            ));
            rows[Tab::AutoMode.index()].extend(policy.rules().iter().map(|(name, rules)| {
                MenuRow::new(
                    format!("{name} · {} effective rules", rules.len()),
                    MenuAction::AutoMode,
                )
            }));
        }
        self.add_workspace_rows(&mut rows[Tab::Workspace.index()], cwd, context);
        rows
    }

    fn add_rule_rows(&self, rows: &mut [Vec<MenuRow>; 6]) {
        if !self.rules.only_managed_permission_rules() && !self.files.rule_destinations().is_empty()
        {
            for (tab, behavior) in [
                (Tab::Allow, RuleBehavior::Allow),
                (Tab::Ask, RuleBehavior::Ask),
                (Tab::Deny, RuleBehavior::Deny),
            ] {
                rows[tab.index()].push(MenuRow::new(
                    "Add a new rule…",
                    MenuAction::AddRule(behavior),
                ));
            }
        }
        for rule in self.rules.listed_permission_rules() {
            let source = match &rule.source {
                PermissionRuleSource::Settings(path) => path.to_string_lossy().into_owned(),
                PermissionRuleSource::CommandLine => "Command line".into(),
                PermissionRuleSource::Managed => "Managed settings".into(),
                PermissionRuleSource::Session => "This session".into(),
            };
            let tab = match rule.behavior {
                RuleBehavior::Allow => Tab::Allow,
                RuleBehavior::Ask => Tab::Ask,
                RuleBehavior::Deny => Tab::Deny,
            };
            let label = format!("{} · {source}", rule.text);
            let removable = match &rule.source {
                PermissionRuleSource::Settings(path) => self.files.can_remove_rule(path),
                PermissionRuleSource::Session => !self.rules.only_managed_permission_rules(),
                _ => false,
            };
            let action = if removable {
                MenuAction::RemoveRule(rule)
            } else {
                MenuAction::Details
            };
            rows[tab.index()].push(MenuRow::new(label, action));
        }
        if !self.rules.only_managed_permission_rules() {
            rows[Tab::Allow.index()].extend(self.summary.iter().filter_map(|line| {
                line.strip_prefix("--allowedTools · allow · ").map(|rule| {
                    MenuRow::new(format!("{rule} · --allowedTools"), MenuAction::Details)
                })
            }));
        }
    }

    fn add_workspace_rows(&self, rows: &mut Vec<MenuRow>, cwd: &Path, context: &ContextFiles) {
        rows.push(MenuRow::new("Add directory…", MenuAction::AddDirectory));
        rows.push(MenuRow::new(
            "Change permission mode…",
            MenuAction::ChangeMode,
        ));
        rows.push(MenuRow::new(
            format!("Working directory · {}", cwd.display()),
            MenuAction::Details,
        ));
        let mut roots = self.rules.additional_directories();
        for directory in context.explicit_workspace_directories() {
            if !roots.contains(&directory) {
                roots.push(directory);
            }
        }
        rows.extend(
            roots
                .into_iter()
                .filter(|directory| directory != cwd)
                .map(|directory| {
                    MenuRow::new(
                        format!("Additional directory · {}", directory.display()),
                        MenuAction::RemoveDirectory(directory),
                    )
                }),
        );
        rows.extend(
            self.tool_summary
                .iter()
                .map(|flag| MenuRow::new(format!("Tool selection · {flag}"), MenuAction::Details)),
        );
    }
}
