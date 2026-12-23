use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use noa_code_tools::SkillHooks;
use serde_json::{Map, Value};

use super::hook_commands::HookCommands;

#[derive(Clone, Default)]
pub(super) struct HookSettings {
    pub(super) commands: HookCommands,
    pub(super) managed: HookCommands,
    pub(super) locked: bool,
    pub(super) disabled: bool,
    pub(super) managed_disabled: bool,
    pub(super) managed_only: bool,
    pub(super) forced_plugins: BTreeSet<String>,
    pub(super) skill_shell_disabled: bool,
    pub(super) status_line: Option<Arc<crate::tui::StatusCommand>>,
    pub(super) managed_status_line: Option<Option<Arc<crate::tui::StatusCommand>>>,
    pub(super) file_suggestion: Option<Arc<crate::file_suggestion::FileSuggestion>>,
    pub(super) managed_file_suggestion: Option<Option<Arc<crate::file_suggestion::FileSuggestion>>>,
}

pub(super) struct PluginHooks {
    pub(super) id: Option<String>,
    pub(super) commands: HookCommands,
}

pub(super) struct RegisteredSkillHooks {
    pub(super) skill: SkillHooks,
    pub(super) commands: HookCommands,
}

pub(super) type HookPlugin<'a> = (&'a Path, &'a Path, Arc<BTreeMap<String, String>>);

#[derive(Clone, Copy)]
pub(super) enum HookRegistration<'a> {
    Settings { managed: bool },
    Plugin(&'a str),
    Skill,
}

pub(in crate::settings) struct HookLayer<'a> {
    pub(in crate::settings) values: Arc<Map<String, Value>>,
    pub(in crate::settings) directory: &'a Path,
    pub(in crate::settings) trusted: bool,
    pub(in crate::settings) source: (&'a str, Option<&'a Path>),
}

impl HookSettings {
    pub(super) fn disabled(&self) -> bool {
        self.managed_disabled || self.disabled && !self.managed_only
    }

    pub(super) fn apply_managed_hook_policy(
        &mut self,
        policy: &crate::settings::managed::PluginPolicy,
    ) {
        self.managed_only = policy.only_managed_hooks();
        self.forced_plugins = policy.forced_plugins();
        if let Some(parent) = policy.applied_parent()
            && parent.get("disableSkillShellExecution") == Some(&Value::Bool(true))
        {
            self.skill_shell_disabled = true;
        }
    }

    pub(super) fn admits_plugin_hooks(&self, plugin: &PluginHooks) -> bool {
        !self.managed_only
            || plugin
                .id
                .as_ref()
                .is_some_and(|id| self.forced_plugins.contains(id))
    }

    pub(super) fn admits_skill_hooks(&self, skill: &SkillHooks) -> bool {
        !self.disabled()
            && (!self.locked || skill.plugin_options.is_some())
            && (!self.managed_only
                || skill
                    .plugin_id
                    .as_ref()
                    .is_some_and(|id| self.forced_plugins.contains(&**id)))
    }

    pub(super) fn configure(
        &mut self,
        layer: &Map<String, Value>,
        trusted: bool,
        source_dir: &Path,
        managed: bool,
        source: (&str, Option<&Path>),
    ) {
        if let Some(disable) = layer.get("disableAllHooks").and_then(Value::as_bool)
            && (trusted || disable)
        {
            if managed {
                self.managed_disabled = disable;
            } else {
                self.disabled = disable;
            }
        }
        if let Some(disable) = layer
            .get("disableSkillShellExecution")
            .and_then(Value::as_bool)
            && (trusted || disable)
        {
            self.skill_shell_disabled = disable;
        }
        if trusted && (managed || !self.locked) {
            if let Some(value) = layer.get("statusLine") {
                let command = crate::tui::StatusCommand::from_config(value).map(Arc::new);
                if managed {
                    self.managed_status_line = Some(command);
                } else {
                    self.status_line = command;
                }
            }
            if let Some(value) = layer.get(crate::file_suggestion::KEY) {
                let command =
                    crate::file_suggestion::FileSuggestion::from_config(value).map(Arc::new);
                if managed {
                    self.managed_file_suggestion = Some(command);
                } else {
                    self.file_suggestion = command;
                }
            }
            self.commands.register(
                layer,
                source_dir,
                None,
                HookRegistration::Settings { managed },
                source,
            );
            if managed {
                self.managed.runtime = self.commands.runtime.clone();
                self.managed.register(
                    layer,
                    source_dir,
                    None,
                    HookRegistration::Settings { managed: true },
                    source,
                );
            }
        }
    }
}
