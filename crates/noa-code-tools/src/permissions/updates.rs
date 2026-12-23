use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use super::directories::directory_input;
use super::{
    Access, ClaudePermissionMode, FilePermissions, PermissionRules, SessionPermissions, normalize,
};

#[derive(Clone)]
pub enum PermissionRuleSource {
    Settings(PathBuf),
    CommandLine,
    Managed,
    Session,
}

pub struct ListedPermissionRule {
    pub source: PermissionRuleSource,
    pub behavior: RuleBehavior,
    pub text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleUpdate {
    tool_name: String,
    rule_content: Option<String>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RuleBehavior {
    Allow,
    Ask,
    Deny,
}

impl From<RuleBehavior> for Access {
    fn from(behavior: RuleBehavior) -> Self {
        match behavior {
            RuleBehavior::Allow => Self::Allow,
            RuleBehavior::Ask => Self::Ask,
            RuleBehavior::Deny => Self::Deny,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PermissionOperation {
    AddRules {
        behavior: RuleBehavior,
        rules: Vec<RuleUpdate>,
    },
    ReplaceRules {
        behavior: RuleBehavior,
        rules: Vec<RuleUpdate>,
    },
    RemoveRules {
        behavior: RuleBehavior,
        rules: Vec<RuleUpdate>,
    },
    SetMode {
        mode: String,
    },
    AddDirectories {
        directories: Vec<PathBuf>,
    },
    RemoveDirectories {
        directories: Vec<PathBuf>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "camelCase")]
pub enum PermissionDestination {
    Session,
    UserSettings,
    ProjectSettings,
    LocalSettings,
}

#[derive(Deserialize)]
pub struct PermissionUpdate {
    pub destination: PermissionDestination,
    #[serde(flatten)]
    pub operation: PermissionOperation,
}

impl PermissionUpdate {
    pub fn parse(value: &Value) -> Result<Vec<Self>, String> {
        serde_json::from_value(value.clone())
            .map_err(|error| format!("Invalid updatedPermissions: {error}"))
    }
}

impl PermissionOperation {
    pub fn changes_rules(&self) -> bool {
        matches!(
            self,
            Self::AddRules { .. } | Self::ReplaceRules { .. } | Self::RemoveRules { .. }
        )
    }

    fn changes_allow_rules(&self) -> bool {
        match self {
            Self::AddRules { behavior, .. }
            | Self::ReplaceRules { behavior, .. }
            | Self::RemoveRules { behavior, .. } => matches!(behavior, RuleBehavior::Allow),
            _ => false,
        }
    }
}

impl RuleBehavior {
    pub fn name(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

impl RuleUpdate {
    pub fn text(&self) -> Result<String, &'static str> {
        let tool = match self.tool_name.as_str() {
            "read" => "Read",
            "write" => "Write",
            "edit" => "Edit",
            "bash" => "Bash",
            "grep" => "Grep",
            "glob" => "Glob",
            "Task" | "task" | "agent" => "Agent",
            name => name,
        };
        if tool.is_empty()
            || !tool
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_*-?".contains(&byte))
        {
            return Err("invalid permission update tool name");
        }
        match self.rule_content.as_deref() {
            None | Some("*") => Ok(tool.to_owned()),
            Some(content) if !content.trim().is_empty() && !content.starts_with('!') => {
                Ok(format!("{tool}({content})"))
            }
            _ => Err("invalid permission update rule content"),
        }
    }
}

impl SessionPermissions {
    fn replace_rules(
        &mut self,
        cwd: &Path,
        behavior: RuleBehavior,
        rules: &[RuleUpdate],
        replace: bool,
    ) -> Result<(), &'static str> {
        let access = behavior.into();
        if replace {
            self.rules.retain(|(kind, _), _| *kind != access);
        }
        for rule in rules {
            self.rules
                .entry((access, rule.text()?))
                .or_insert_with(|| cwd.to_owned());
        }
        Ok(())
    }

    fn update(
        &mut self,
        cwd: &Path,
        updates: Vec<PermissionUpdate>,
    ) -> Result<Option<ClaudePermissionMode>, String> {
        let mut mode = None;
        let mut rules_changed = false;
        for entry in updates {
            match entry.operation {
                PermissionOperation::AddRules { behavior, rules } => {
                    self.replace_rules(cwd, behavior, &rules, false)?;
                    rules_changed = true;
                }
                PermissionOperation::ReplaceRules { behavior, rules } => {
                    self.replace_rules(cwd, behavior, &rules, true)?;
                    rules_changed = true;
                }
                PermissionOperation::RemoveRules { behavior, rules } => {
                    let access = behavior.into();
                    for rule in rules {
                        self.rules.remove(&(access, rule.text()?));
                    }
                    rules_changed = true;
                }
                PermissionOperation::SetMode { mode: next } => mode = Some(next.parse()?),
                PermissionOperation::AddDirectories { directories } => {
                    for path in directories {
                        let directory = PermissionRules::directory_target(cwd, &path)
                            .map_err(|error| format!("{}: {error}", path.display()))?;
                        self.removed_directories.remove(&directory);
                        if directory != cwd && !self.directories.contains(&directory) {
                            self.directories.push(directory);
                        }
                    }
                }
                PermissionOperation::RemoveDirectories { directories } => {
                    for path in directories {
                        let requested = directory_input(cwd, &path)
                            .map_err(|error| format!("{}: {error}", path.display()))?;
                        let directory = requested
                            .canonicalize()
                            .unwrap_or_else(|_| normalize(&requested));
                        self.directories.retain(|approved| approved != &directory);
                    }
                }
            }
        }
        if rules_changed {
            self.compile_rules()?;
        }
        Ok(mode)
    }

    fn compile_rules(&mut self) -> Result<(), String> {
        let mut compiler = PermissionRules::default();
        for ((access, rule), anchor) in &self.rules {
            let key = match access {
                Access::Allow => continue,
                Access::Ask => "ask",
                Access::Deny => "deny",
                Access::Review => unreachable!("review is not a configured permission rule"),
            };
            let settings = json!({"permissions":{key:[rule]}});
            compiler.add_settings(anchor, anchor, false, settings.as_object().unwrap())?;
        }
        self.restrictions = compiler.base.clone();
        for ((access, rule), anchor) in &self.rules {
            if *access == Access::Allow {
                compiler.add_allow_rules(anchor, anchor, [rule.as_str()])?;
            }
        }
        self.compiled = compiler.base;
        Ok(())
    }
}

impl PermissionRules {
    pub fn validate_permission_updates(cwd: &Path, value: &Value) -> Result<(), String> {
        SessionPermissions::default().update(cwd, PermissionUpdate::parse(value)?)?;
        Ok(())
    }

    pub fn apply_session_updates(
        &self,
        cwd: &Path,
        value: &Value,
        prepare_mode: impl FnOnce(ClaudePermissionMode, bool) -> Result<bool, &'static str>,
    ) -> Result<(), String> {
        let updates = PermissionUpdate::parse(value)?;
        if updates
            .iter()
            .any(|entry| entry.destination != PermissionDestination::Session)
        {
            return Err("expected session permission updates".into());
        }
        let mut state = self.session.write().expect("session permissions");
        let mut next = state.clone();
        let updates = if self.only_managed_permission_rules() {
            updates
                .into_iter()
                .filter(|entry| !entry.operation.changes_allow_rules())
                .collect()
        } else {
            updates
        };
        if let Some(mode) = next.update(cwd, updates)?
            && prepare_mode(
                mode,
                state.mode.or_else(|| self.recorded_mode()) == Some(ClaudePermissionMode::Plan),
            )?
        {
            next.mode = Some(mode);
        }
        *state = next;
        self.directory_changes.send_modify(|_| {});
        Ok(())
    }

    pub fn remove_session_rule(&self, behavior: RuleBehavior, text: &str) -> Result<(), String> {
        let mut state = self.session.write().expect("session permissions");
        if self.only_managed_permission_rules() {
            return Err("Permission rules are managed by your organization.".into());
        }
        let mut next = state.clone();
        if next
            .rules
            .remove(&(behavior.into(), text.to_owned()))
            .is_some()
        {
            next.compile_rules()?;
            *state = next;
        }
        Ok(())
    }

    pub fn listed_permission_rules(&self) -> Vec<ListedPermissionRule> {
        let session = self.session.read().expect("session permissions");
        let settings = self.settings.read().expect("file permissions");
        let mut rules = Vec::new();
        let mut append =
            |layer: &FilePermissions, source: PermissionRuleSource| {
                rules.extend(layer.listed_rules.iter().map(|(behavior, text)| {
                    ListedPermissionRule {
                        source: source.clone(),
                        behavior: *behavior,
                        text: text.clone(),
                    }
                }));
            };
        if !settings.managed_only {
            for (path, layer) in &settings.sources {
                append(layer, PermissionRuleSource::Settings(path.clone()));
            }
            append(&settings.explicit, PermissionRuleSource::CommandLine);
            append(&settings.flags, PermissionRuleSource::CommandLine);
        }
        for layer in &settings.managed {
            append(layer, PermissionRuleSource::Managed);
        }
        rules.extend(session.rules.keys().filter_map(|(access, text)| {
            let behavior = match access {
                Access::Allow if !settings.managed_only => RuleBehavior::Allow,
                Access::Ask => RuleBehavior::Ask,
                Access::Deny => RuleBehavior::Deny,
                Access::Allow | Access::Review => return None,
            };
            Some(ListedPermissionRule {
                source: PermissionRuleSource::Session,
                behavior,
                text: text.clone(),
            })
        }));
        rules
    }
}
