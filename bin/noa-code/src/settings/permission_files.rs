use std::collections::BTreeMap;
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use noa_code_agent::InstructionSources;
use noa_code_tools::{
    ClaudePermissionMode, FilePermissions, PermissionDestination, PermissionOperation,
    PermissionRules, PermissionUpdate, RuleBehavior, SandboxControl,
};
use serde_json::{Map, Value, json};

use super::local::{FILE, LocalSettings, SettingsFile, private_directory, read_object};
use super::workspace_trust::workspace_permission_entries;

mod ledger;
mod operations;
mod source;

use ledger::{approved_values, key, lookup};
use operations::update_layer;
use source::Source;

const APPROVAL_FILE: &str = "settings-permissions.json";

#[derive(Clone, Default)]
pub struct PermissionFiles {
    sources: BTreeMap<PermissionDestination, Source>,
    state: Option<PathBuf>,
    user_allow_after_write: Arc<RwLock<Option<Vec<Value>>>>,
    managed_summary: Arc<RwLock<Vec<String>>>,
    pub(super) config_files: super::config_changes::Files,
    trusted_workspace_grants: bool,
    inspect_local_settings: bool,
    config_home: Option<PathBuf>,
}

impl PermissionFiles {
    pub(super) fn new(
        cwd: &Path,
        user: Option<&Path>,
        sources: InstructionSources,
        local: Option<LocalSettings>,
    ) -> Self {
        use PermissionDestination::*;
        let mut files = BTreeMap::new();
        if let Some(dir) = user.filter(|_| sources.user) {
            files.insert(
                UserSettings,
                Source::new(cwd, crate::paths::user_settings_path(dir), false, None),
            );
        }
        if super::layer_sources::use_project_settings(cwd, user, sources) {
            files.insert(
                ProjectSettings,
                Source::new(cwd, cwd.join(".claude/settings.json"), true, None),
            );
        }
        if let Some(local) = local {
            files.insert(
                LocalSettings,
                Source::new(cwd, local.root.join(FILE), true, Some(local)),
            );
        }
        Self {
            sources: files,
            state: crate::managed_sessions::state_directory()
                .ok()
                .map(|state| state.join("local-permissions")),
            user_allow_after_write: Arc::default(),
            config_files: Default::default(),
            ..Self::default()
        }
    }

    pub(super) fn set_workspace_trust(
        &mut self,
        trusted_workspace_grants: bool,
        inspect_local_settings: bool,
        user: Option<&Path>,
    ) {
        self.trusted_workspace_grants = trusted_workspace_grants;
        self.inspect_local_settings = inspect_local_settings;
        self.config_home = user
            .filter(|dir| dir.file_name().is_some_and(|name| name == ".claude"))
            .and_then(Path::parent)
            .and_then(|path| path.canonicalize().ok())
            .or_else(|| std::env::home_dir().and_then(|home| home.canonicalize().ok()));
    }

    pub(super) fn grants_workspace_settings(&self, root: &Path, path: &Path) -> bool {
        self.trusted_workspace_grants || self.personal_local_settings(root, path)
    }

    fn personal_local_settings(&self, root: &Path, path: &Path) -> bool {
        if path.strip_prefix(root).ok() != Some(Path::new(FILE)) {
            return false;
        }
        if self.inspect_local_settings {
            return LocalSettings::check_personal_path(root, path).is_ok();
        }
        self.config_home.as_deref() == Some(root)
            && LocalSettings::check_owned_settings_path(path).is_ok()
    }

    pub fn check_destinations(&self, entries: &[PermissionUpdate]) -> Result<(), String> {
        for entry in entries {
            if entry.destination != PermissionDestination::Session
                && !self.sources.contains_key(&entry.destination)
            {
                return Err(format!(
                    "Permission update destination {:?} is unavailable",
                    entry.destination
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn rule_destinations(&self) -> Vec<(PermissionDestination, &'static str)> {
        [
            (
                PermissionDestination::LocalSettings,
                "Local project settings",
            ),
            (PermissionDestination::ProjectSettings, "Project settings"),
            (PermissionDestination::UserSettings, "Personal settings"),
        ]
        .into_iter()
        .filter(|(destination, _)| self.sources.contains_key(destination))
        .collect()
    }

    pub(crate) fn can_remove_rule(&self, path: &Path) -> bool {
        self.sources.values().any(|source| source.path == path)
    }

    pub(crate) fn remove_rule(
        &self,
        rules: &PermissionRules,
        path: &Path,
        behavior: RuleBehavior,
        text: &str,
    ) -> io::Result<()> {
        let source = self
            .sources
            .values()
            .find(|source| source.path == path && !rules.only_managed_permission_rules())
            .ok_or_else(|| io::Error::other("These permission settings are read-only"))?;
        self.save(source, rules, |settings, approved| {
            let kind = behavior.name();
            let remove = |layer: &mut Map<String, Value>| {
                if let Some(entries) = layer.get_mut(kind).and_then(Value::as_array_mut) {
                    entries.retain(|entry| entry.as_str() != Some(text));
                }
            };
            if let Some(permissions) = settings
                .get_mut("permissions")
                .and_then(Value::as_object_mut)
            {
                remove(permissions);
            }
            if behavior == RuleBehavior::Allow {
                remove(approved);
            }
            Ok(())
        })
    }

    pub(crate) fn local_path(&self) -> Option<&Path> {
        Some(
            &self
                .sources
                .get(&PermissionDestination::LocalSettings)?
                .path,
        )
    }

    pub(crate) fn save_sandbox(
        &self,
        rules: &PermissionRules,
        fields: &[(SandboxControl, Option<bool>)],
    ) -> io::Result<()> {
        if rules.sandbox_controls_overridden() {
            return Err(io::Error::other(
                "Higher-priority settings control the sandbox",
            ));
        }
        let source = self
            .sources
            .get(&PermissionDestination::LocalSettings)
            .ok_or_else(|| io::Error::other("Local project settings are unavailable"))?;
        source
            .local
            .as_ref()
            .expect("local settings source")
            .check_personal_file()?;
        let file = source.open()?;
        let mut settings = file.object.clone();
        let mut active = self.accepted_settings(&source.path, &settings);
        for layer in [&mut settings, &mut active] {
            let sandbox = layer.entry("sandbox").or_insert_with(|| json!({}));
            if sandbox.is_null() {
                *sandbox = json!({});
            }
            let sandbox = sandbox
                .as_object_mut()
                .ok_or_else(|| io::Error::other("expected a sandbox object"))?;
            for &(control, value) in fields {
                let key = control.key();
                if let Some(value) = value {
                    sandbox.insert(key.into(), Value::Bool(value));
                } else {
                    sandbox.remove(key);
                }
            }
            if sandbox.is_empty() {
                layer.remove("sandbox");
            }
        }
        file.save(&settings)?;
        self.config_files
            .saved_fields(&source.path, &settings, &active, &["sandbox"]);
        rules.update_file_sandbox(source.path.clone(), fields);
        Ok(())
    }

    pub(crate) fn user_path(&self) -> io::Result<PathBuf> {
        let path = std::path::absolute(&self.user_source()?.path)?;
        for parent in path.ancestors().skip(1) {
            match parent.canonicalize() {
                Ok(directory) => {
                    return Ok(directory.join(path.strip_prefix(parent).expect("ancestor path")));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other(
            "Cannot resolve the personal settings directory.",
        ))
    }

    pub(crate) fn user_default_mode(&self, path: &Path) -> io::Result<Option<Value>> {
        if self.user_path()? != path {
            return Err(io::Error::other("Personal settings changed location."));
        }
        let settings = read_object(path, path.parent().expect("personal settings directory"))?;
        personal_default_mode(&settings).map(|mode| mode.cloned())
    }

    pub(crate) fn save_user_default_mode(
        &self,
        path: &Path,
        mode: ClaudePermissionMode,
        reviewed: Option<&Value>,
    ) -> io::Result<()> {
        if self.user_path()? != path {
            return Err(io::Error::other(
                "Personal settings changed location during review.",
            ));
        }
        let source = self.user_source()?;
        let directory = path.parent().expect("personal settings directory");
        let file = SettingsFile::open(directory, "settings.json", true)?;
        if personal_default_mode(&file.object)? != reviewed {
            return Err(io::Error::other(
                "Personal default permission mode changed during review",
            ));
        }
        let mut settings = file.object.clone();
        let mut active = self.accepted_settings(&source.path, &file.object);
        let operation = PermissionOperation::SetMode {
            mode: mode.name().into(),
        };
        for layer in [&mut settings, &mut active] {
            update_layer(
                &source.cwd,
                source.anchor(),
                layer,
                &mut Map::new(),
                &[&operation],
            )?;
        }
        file.save(&settings)?;
        self.config_files
            .saved_fields(&source.path, &settings, &active, &["permissions"]);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn with_test_state(mut self, state: PathBuf) -> Self {
        self.state = Some(state);
        self
    }

    pub(super) fn approvals(
        &self,
        path: &Path,
        settings: &Map<String, Value>,
        local: Option<&LocalSettings>,
    ) -> io::Result<Map<String, Value>> {
        let Some(state) = self
            .state
            .as_deref()
            .map(private_directory)
            .transpose()?
            .flatten()
        else {
            return approved_values(Map::new(), local, settings);
        };
        let ledger = read_object(&state.join(APPROVAL_FILE), &state)?;
        approved_values(lookup(&ledger, path)?, local, settings)
    }

    pub fn apply(
        &self,
        rules: &PermissionRules,
        cwd: &Path,
        destination: PermissionDestination,
        operations: &[&PermissionOperation],
    ) -> Result<(), String> {
        let active_operations;
        let operations = if rules.only_managed_permission_rules() {
            active_operations = operations
                .iter()
                .copied()
                .filter(|operation| !operation.changes_rules())
                .collect::<Vec<_>>();
            if active_operations.is_empty() {
                return Ok(());
            }
            active_operations.as_slice()
        } else {
            operations
        };
        let Some(source) = self.sources.get(&destination) else {
            return Err(format!(
                "Permission update destination {destination:?} is unavailable"
            ));
        };
        self.save(source, rules, |settings, approved| {
            update_layer(cwd, &source.cwd, settings, approved, operations)
        })
        .map_err(|error| format!("{}: {error}", source.path.display()))
    }

    pub(crate) fn user_allow_rules(&self) -> io::Result<Vec<Value>> {
        let source = self.user_source()?;
        let file = source.open()?;
        Ok(user_allow(&file.object))
    }

    pub(crate) fn remove_reviewed_user_allow_rules(
        &self,
        rules: &PermissionRules,
        reviewed: &[Value],
        selected: &[Value],
    ) -> io::Result<()> {
        if rules.only_managed_permission_rules() {
            return Ok(());
        }
        let source = self.user_source()?;
        let file = source.open()?;
        let mut active = self.accepted_settings(&source.path, &file.object);
        let mut settings = file.object.clone();
        let current = settings
            .get_mut("permissions")
            .and_then(|permissions| permissions.get_mut("allow"))
            .and_then(Value::as_array_mut)
            .filter(|entries| entries.as_slice() == reviewed)
            .ok_or_else(|| io::Error::other("Personal allow rules changed during review"))?;
        current.retain(|entry| !selected.contains(entry));
        if let Some(current) = active
            .get_mut("permissions")
            .and_then(|permissions| permissions.get_mut("allow"))
            .and_then(Value::as_array_mut)
        {
            current.retain(|entry| !selected.contains(entry));
        }
        let verified =
            FilePermissions::compile(&source.cwd, source.anchor(), false, &active, &Map::new())
                .map_err(io::Error::other)?;
        file.save(&settings)?;
        self.config_files
            .saved_fields(&source.path, &settings, &active, &["permissions"]);
        rules.update_file_permissions(source.path.clone(), verified);
        self.publish_user_allow(&active);
        Ok(())
    }

    pub(crate) fn updated_user_allow_summary(&self) -> Option<(String, Vec<String>)> {
        let source = self.user_source().ok()?;
        let prefix = format!(
            "{} · allow · ",
            crate::tui::safe_text(&source.path.to_string_lossy())
        );
        let rules = self
            .user_allow_after_write
            .read()
            .expect("personal allow rules");
        let lines = rules
            .as_ref()?
            .iter()
            .filter_map(Value::as_str)
            .map(|rule| format!("{prefix}{}", crate::tui::safe_text(rule)))
            .collect();
        Some((prefix, lines))
    }

    pub(super) fn replace_managed_summary(&self, layers: &[Map<String, Value>]) {
        let mut lines = Vec::new();
        for layer in layers {
            for behavior in ["allow", "ask", "deny"] {
                lines.extend(workspace_permission_entries(layer, behavior).map(|rule| {
                    format!(
                        "managed settings · {behavior} · {}",
                        crate::tui::safe_text(rule)
                    )
                }));
            }
        }
        *self
            .managed_summary
            .write()
            .expect("managed permission summary") = lines;
    }

    pub(crate) fn managed_summary(&self) -> Vec<String> {
        self.managed_summary
            .read()
            .expect("managed permission summary")
            .clone()
    }

    fn publish_user_allow(&self, settings: &Map<String, Value>) {
        *self
            .user_allow_after_write
            .write()
            .expect("personal allow rules") = Some(user_allow(settings));
    }

    fn user_source(&self) -> io::Result<&Source> {
        self.sources
            .get(&PermissionDestination::UserSettings)
            .ok_or_else(|| io::Error::other("Personal permission settings are unavailable"))
    }

    pub(crate) fn personal_rules_path(&self) -> Option<&Path> {
        self.user_source().ok().map(|source| source.path.as_path())
    }

    fn accepted_settings(&self, path: &Path, disk: &Map<String, Value>) -> Map<String, Value> {
        match self.config_files.accepted(path) {
            Some(layer) => layer.as_deref().cloned().unwrap_or_default(),
            None => disk.clone(),
        }
    }

    fn compile_source(
        &self,
        source: &Source,
        settings: &Map<String, Value>,
        approved: &Map<String, Value>,
    ) -> io::Result<FilePermissions> {
        let root = source
            .local
            .as_ref()
            .map_or(source.cwd.as_path(), |local| local.root.as_path());
        FilePermissions::compile_with_workspace_grants(
            &source.cwd,
            source.anchor(),
            source.workspace,
            settings,
            approved,
            source.workspace && self.grants_workspace_settings(root, &source.path),
        )
        .map_err(io::Error::other)
    }

    fn save(
        &self,
        source: &Source,
        rules: &PermissionRules,
        update: impl Fn(&mut Map<String, Value>, &mut Map<String, Value>) -> io::Result<()>,
    ) -> io::Result<()> {
        if let Some(local) = &source.local {
            local.check_personal_file()?;
        }
        let path = &source.path;
        let file = source.open()?;
        let ledger = if source.workspace {
            let state = self
                .state
                .as_deref()
                .ok_or_else(|| io::Error::other("no user state directory"))?;
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(state)?;
            let state = private_directory(state)?
                .ok_or_else(|| io::Error::other("permission state is not private"))?;
            Some(SettingsFile::open(&state, APPROVAL_FILE, false)?)
        } else {
            None
        };
        let old_approvals = match &ledger {
            Some(ledger) => lookup(&ledger.object, path)?,
            None => Map::new(),
        };
        let mut approved = old_approvals.clone();
        let mut settings = file.object.clone();
        let previous = self.accepted_settings(path, &file.object);
        update(&mut settings, &mut approved)?;
        let active = if previous == file.object {
            settings.clone()
        } else {
            let mut active = previous.clone();
            update(&mut active, &mut old_approvals.clone())?;
            active
        };
        let effective = approved_values(approved.clone(), source.local.as_ref(), &active)?;
        let verified = self.compile_source(source, &active, &effective)?;
        let fallback = if ledger.is_some() {
            let effective = approved_values(old_approvals, source.local.as_ref(), &previous)?;
            Some(self.compile_source(source, &previous, &effective)?)
        } else {
            None
        };
        file.save(&settings)?;
        if let Some(ledger) = ledger {
            let mut state = ledger.object.clone();
            state.insert(key(path)?.into(), Value::Object(approved));
            if let Err(error) = ledger.save(&state) {
                self.config_files
                    .saved_fields(path, &settings, &previous, &["permissions"]);
                rules.update_file_permissions(
                    path.clone(),
                    fallback.expect("workspace file policy"),
                );
                return Err(error);
            }
        }
        self.config_files
            .saved_fields(path, &settings, &active, &["permissions"]);
        rules.update_file_permissions(path.clone(), verified);
        if !source.workspace {
            self.publish_user_allow(&active);
        }
        Ok(())
    }
}

fn user_allow(settings: &Map<String, Value>) -> Vec<Value> {
    settings
        .get("permissions")
        .and_then(|permissions| permissions.get("allow"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn personal_default_mode(settings: &Map<String, Value>) -> io::Result<Option<&Value>> {
    match settings.get("permissions") {
        Some(Value::Object(permissions)) => Ok(permissions.get("defaultMode")),
        Some(_) => Err(io::Error::other("expected a permissions object")),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests;
