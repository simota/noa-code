use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::directories::directory_input;
use super::{
    Access, ClaudePermissionMode, FilePermissions, PermissionRules, WebTool, normalize, strings,
};
use crate::PermissionMode;

#[derive(Clone, Default)]
pub struct SandboxSettings {
    enabled: Option<bool>,
    auto_allow: Option<bool>,
    pub(super) allow_unsandboxed: Option<bool>,
    fail_if_unavailable: Option<bool>,
    from_repository: bool,
    unsupported: BTreeSet<String>,
    pub(super) write: Vec<crate::sandbox::WritePath>,
    pub(super) repository_write: Vec<crate::sandbox::WritePath>,
    strict_network: bool,
    domain_denials: bool,
    pub(crate) denied: crate::sandbox::PathDenials,
}

#[derive(Clone, Copy)]
pub enum SandboxControl {
    Enabled,
    AutoAllow,
    AllowUnsandboxed,
}

impl SandboxControl {
    pub fn key(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::AutoAllow => "autoAllowBashIfSandboxed",
            Self::AllowUnsandboxed => "allowUnsandboxedCommands",
        }
    }
}

impl SandboxSettings {
    pub(super) fn read(
        settings: &Map<String, Value>,
        source: &Path,
        repository: bool,
        trusted: bool,
    ) -> Self {
        let Some(value) = settings.get("sandbox") else {
            return Self::default();
        };
        let Some(fields) = value.as_object() else {
            return Self::default();
        };
        let flag = |key| fields.get(key).and_then(Value::as_bool);
        let mut result = Self {
            enabled: flag("enabled"),
            auto_allow: flag("autoAllowBashIfSandboxed").filter(|enabled| trusted || !enabled),
            allow_unsandboxed: flag("allowUnsandboxedCommands")
                .filter(|enabled| trusted || !enabled),
            fail_if_unavailable: flag("failIfUnavailable"),
            from_repository: repository,
            unsupported: fields
                .iter()
                .filter(|(key, value)| {
                    !matches!(
                        key.as_str(),
                        "enabled"
                            | "autoAllowBashIfSandboxed"
                            | "allowUnsandboxedCommands"
                            | "failIfUnavailable"
                            | "filesystem"
                            | "network"
                    ) && sandbox_field_set(value)
                })
                .map(|(key, _)| key.clone())
                .collect(),
            ..Self::default()
        };
        result.read_filesystem(fields.get("filesystem"), source, repository, trusted);
        result.read_network(fields.get("network"), repository);
        result
    }

    fn read_filesystem(
        &mut self,
        value: Option<&Value>,
        source: &Path,
        repository: bool,
        trusted: bool,
    ) {
        let Some(value) = value.filter(|value| sandbox_field_set(value)) else {
            return;
        };
        let Some(fields) = value.as_object() else {
            self.unsupported.insert("filesystem".into());
            return;
        };
        for (key, value) in fields.iter().filter(|(_, value)| sandbox_field_set(value)) {
            match key.as_str() {
                "allowWrite" if !trusted => (),
                "allowWrite"
                    if value
                        .as_array()
                        .is_some_and(|paths| paths.iter().all(Value::is_string)) =>
                {
                    let paths = if repository {
                        &mut self.repository_write
                    } else {
                        &mut self.write
                    };
                    for path in strings(Some(value)) {
                        if path.is_empty() || path.contains(['*', '?', '[', ']']) {
                            self.unsupported.insert("filesystem.allowWrite".into());
                            continue;
                        }
                        let approved = directory_input(source, Path::new(path))
                            .and_then(|absolute| crate::sandbox::WritePath::resolve(&absolute));
                        match approved {
                            Ok(approved) => paths.push(approved),
                            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                            Err(_) => {
                                self.unsupported.insert("filesystem.allowWrite".into());
                            }
                        }
                    }
                }
                "disabled" if value == &Value::Bool(false) => (),
                "denyRead" | "denyWrite"
                    if value
                        .as_array()
                        .is_some_and(|paths| paths.iter().all(Value::is_string)) =>
                {
                    if key == "denyRead" && !cfg!(target_os = "macos") {
                        self.unsupported.insert("filesystem.denyRead".into());
                    }
                    let paths = if key == "denyRead" {
                        &mut self.denied.read
                    } else {
                        &mut self.denied.write
                    };
                    for path in strings(Some(value)) {
                        if cfg!(target_os = "macos")
                            && path.contains(['*', '?', '['])
                            && !path.contains(['"', '\\'])
                            && !path.chars().any(char::is_control)
                        {
                            continue;
                        }
                        if path.is_empty()
                            || path.trim_end() != path
                            || path.contains(['*', '?', '[', ']', '\\'])
                            || path.chars().any(char::is_control)
                        {
                            self.unsupported.insert(format!("filesystem.{key}"));
                            continue;
                        }
                        match directory_input(source, Path::new(path)) {
                            Ok(path) => {
                                if let Ok(actual) = path.canonicalize() {
                                    paths.insert(actual);
                                }
                                paths.insert(normalize(&path));
                            }
                            Err(_) => {
                                self.unsupported.insert(format!("filesystem.{key}"));
                            }
                        }
                    }
                }
                _ => {
                    self.unsupported.insert(format!("filesystem.{key}"));
                }
            }
        }
    }

    fn read_network(&mut self, value: Option<&Value>, repository: bool) {
        let Some(value) = value.filter(|value| sandbox_field_set(value)) else {
            return;
        };
        let Some(fields) = value.as_object() else {
            self.unsupported.insert("network".into());
            return;
        };
        for (key, value) in fields.iter().filter(|(_, value)| sandbox_field_set(value)) {
            match key.as_str() {
                "strictAllowlist" if value.is_boolean() => {
                    self.strict_network = !repository && value == &Value::Bool(true)
                }
                "deniedDomains"
                    if value
                        .as_array()
                        .is_some_and(|domains| domains.iter().all(Value::is_string)) =>
                {
                    self.domain_denials = true
                }
                "allowManagedDomainsOnly" | "allowLocalBinding" if value == &Value::Bool(false) => {
                }
                _ => {
                    self.unsupported.insert(format!("network.{key}"));
                }
            }
        }
    }

    pub(super) fn merge(&mut self, layer: &Self, admin_required: bool) {
        if self.enabled != Some(true) {
            self.enabled = layer.enabled.or(self.enabled);
        }
        self.auto_allow = layer.auto_allow.or(self.auto_allow);
        if self.allow_unsandboxed != Some(false) {
            self.allow_unsandboxed = layer.allow_unsandboxed.or(self.allow_unsandboxed);
        }
        if !(admin_required && layer.from_repository && layer.fail_if_unavailable == Some(false)) {
            self.fail_if_unavailable = layer.fail_if_unavailable.or(self.fail_if_unavailable);
        }
        self.unsupported.extend(layer.unsupported.iter().cloned());
        self.write.extend(layer.write.iter().cloned());
        self.repository_write
            .extend(layer.repository_write.iter().cloned());
        self.strict_network |= layer.strict_network;
        self.domain_denials |= layer.domain_denials;
        self.denied.extend(&layer.denied);
    }

    fn controls_set(&self) -> bool {
        self.enabled.is_some() || self.auto_allow.is_some() || self.allow_unsandboxed.is_some()
    }

    pub fn enabled(&self) -> bool {
        self.enabled == Some(true)
    }

    pub fn fail_if_unavailable(&self) -> bool {
        self.fail_if_unavailable == Some(true)
    }

    pub fn auto_allow(&self) -> bool {
        self.enabled() && self.auto_allow == Some(true) && self.unsupported.is_empty()
    }

    pub fn allows_unsandboxed(&self) -> bool {
        self.allow_unsandboxed != Some(false) && !self.strict_network() && self.denied.is_empty()
    }

    pub fn strict_network(&self) -> bool {
        self.enabled() && self.strict_network
    }

    pub fn write_paths(&self) -> impl Iterator<Item = &Path> {
        self.write
            .iter()
            .chain(&self.repository_write)
            .map(crate::sandbox::WritePath::path)
    }

    pub fn denied_reads(&self) -> impl Iterator<Item = &Path> {
        self.denied.read.iter().map(PathBuf::as_path)
    }

    pub fn denied_writes(&self) -> impl Iterator<Item = &Path> {
        self.denied.write.iter().map(PathBuf::as_path)
    }

    pub(crate) fn bash_policy(&self) -> crate::sandbox::BashPolicy {
        let mut write_paths = Vec::new();
        if self.enabled() {
            for grant in self.write.iter().chain(&self.repository_write) {
                if !write_paths.contains(grant) {
                    write_paths.push(grant.clone());
                }
            }
        }
        crate::sandbox::BashPolicy {
            write_paths,
            block_network_sockets: self.strict_network(),
            denied: if self.enabled() {
                self.denied.clone()
            } else {
                crate::sandbox::PathDenials::default()
            },
        }
    }

    pub fn unsupported(&self) -> &BTreeSet<String> {
        &self.unsupported
    }
}

fn sandbox_field_set(value: &Value) -> bool {
    !value.is_null()
        && !value.as_object().is_some_and(Map::is_empty)
        && !value.as_array().is_some_and(Vec::is_empty)
}

impl PermissionRules {
    pub fn update_file_sandbox(&self, path: PathBuf, changes: &[(SandboxControl, Option<bool>)]) {
        let mut state = self.settings.write().expect("file permissions");
        let index =
            if let Some(index) = state.sources.iter().position(|(source, _)| *source == path) {
                index
            } else {
                let index = state.sources.len();
                state.sources.push((path, FilePermissions::default()));
                index
            };
        let sandbox = &mut state.sources[index].1.sandbox;
        for &(control, value) in changes {
            match control {
                SandboxControl::Enabled => sandbox.enabled = value,
                SandboxControl::AutoAllow => sandbox.auto_allow = value,
                SandboxControl::AllowUnsandboxed => sandbox.allow_unsandboxed = value,
            }
        }
        state.refresh();
    }

    pub fn sandbox_settings(&self) -> SandboxSettings {
        let mut settings = self
            .settings
            .read()
            .expect("file permissions")
            .combined
            .sandbox
            .clone();
        if self.sandbox {
            settings.enabled = Some(true);
            settings.unsupported.insert("legacy sandbox policy".into());
        }
        if settings.domain_denials && !settings.strict_network {
            settings.unsupported.insert("network.deniedDomains".into());
        }
        if settings.strict_network
            && self.any_rule_set(|rules| {
                rules.web.iter().any(|((tool, domain), access)| {
                    *tool == WebTool::Fetch && !domain.is_empty() && *access == Access::Allow
                })
            })
        {
            settings
                .unsupported
                .insert("network domain allowlist".into());
        }
        if self.workspace_writes.is_some()
            || self.restricted_file_root.is_some()
            || self.isolated_worktree()
        {
            settings.write.clear();
            settings.repository_write.clear();
        }
        if let Some(worktree) = &self.worktree_paths {
            for denied in [&mut settings.denied.read, &mut settings.denied.write] {
                let aliases = denied
                    .iter()
                    .filter_map(|path| {
                        if worktree.origin.starts_with(path) {
                            Some(worktree.root.clone())
                        } else {
                            worktree.in_worktree(path)
                        }
                    })
                    .collect::<Vec<_>>();
                denied.extend(aliases);
            }
        }
        settings
    }

    pub fn check_required_sandbox(
        &self,
        cwd: &Path,
        base: PermissionMode,
        protected: &crate::ProtectedPaths,
    ) -> io::Result<()> {
        let settings = self.sandbox_settings();
        if settings.enabled() && settings.fail_if_unavailable() {
            self.probe_sandbox_policy(cwd, base, protected, settings)?;
        }
        Ok(())
    }

    pub fn probe_configured_sandbox(
        &self,
        cwd: &Path,
        base: PermissionMode,
        protected: &crate::ProtectedPaths,
    ) -> io::Result<()> {
        self.probe_sandbox_policy(cwd, base, protected, self.sandbox_settings())
    }

    fn probe_sandbox_policy(
        &self,
        cwd: &Path,
        base: PermissionMode,
        protected: &crate::ProtectedPaths,
        mut settings: SandboxSettings,
    ) -> io::Result<()> {
        if !settings.unsupported().is_empty() {
            let fields = settings
                .unsupported()
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported sandbox settings: {fields}"),
            ));
        }
        settings.enabled = Some(true);
        let mode = self.bash_sandbox_mode(base, true);
        crate::sandbox::probe(
            mode,
            cwd,
            &self.bash_directories(cwd)?,
            protected,
            &settings.bash_policy(),
        )
    }

    pub fn sandbox_controls_overridden(&self) -> bool {
        let state = self.settings.read().expect("file permissions");
        self.sandbox
            || state.explicit.sandbox.controls_set()
            || state.flags.sandbox.controls_set()
            || state
                .managed
                .iter()
                .any(|layer| layer.sandbox.controls_set())
    }

    pub fn sandbox_mode(&self, base: PermissionMode) -> PermissionMode {
        let mode = if base == PermissionMode::ReadOnly {
            base
        } else {
            self.active_mode()
                .map_or(base, ClaudePermissionMode::sandbox_mode)
        };
        if self.isolated_worktree() && mode == PermissionMode::Full {
            PermissionMode::WorkspaceWrite
        } else {
            mode
        }
    }

    pub(crate) fn bash_sandbox_mode(
        &self,
        base: PermissionMode,
        require_sandbox: bool,
    ) -> PermissionMode {
        match self.sandbox_mode(base) {
            PermissionMode::Full if require_sandbox => PermissionMode::WorkspaceWrite,
            mode => mode,
        }
    }

    pub(crate) fn bash_directories(&self, cwd: &Path) -> io::Result<Vec<PathBuf>> {
        if let Some(worktree) = self.worktree() {
            if !cwd
                .canonicalize()
                .is_ok_and(|resolved| resolved == cwd && self.worktree_allows_write(cwd, &resolved))
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "working directory changed after worktree isolation was configured",
                ));
            }
            Ok((worktree != cwd)
                .then(|| worktree.to_owned())
                .into_iter()
                .collect())
        } else {
            Ok(self.additional_directories())
        }
    }
}
