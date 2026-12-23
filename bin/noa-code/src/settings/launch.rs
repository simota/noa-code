use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use noa_code_agent::InstructionSources;
use noa_code_tools::FilePermissions;
use serde_json::{Map, Value};

use crate::api_key_helper::{ApiKeyHelper, DEFAULT_TTL_MS, TTL_ENV};
use crate::tui;

use super::config_changes::Files as ConfigFiles;
use super::directory::DirectorySettings;
use super::environment::{enabled_switch, provider_managed_by_host};
use super::layer_sources::{SettingsLayer, env_text, file_layers, hook_source_label, is_true};
use super::model_policy::{ModelPolicy, collect_model_overrides, remove_managed_model_pins};
use super::permission_files::PermissionFiles;
use super::workspace_trust::{
    workspace_permission_entries, workspace_permissions_trusted, workspace_trusted,
};
use super::{
    AUTO_MODE_SETUP_OFFER_DISMISSED, DISABLE_BG_STABLE_PATH_ENV, QUESTION_TIMEOUT,
    SKIP_AUTO_PERMISSION_PROMPT, SKIP_DANGEROUS_MODE_PERMISSION_PROMPT, Settings,
    USE_AUTO_MODE_DURING_PLAN, VIM_INSERT_REMAPS, config_changes, local, managed,
    model_environment,
};

#[derive(Clone, Copy, Default)]
pub(crate) struct LaunchMode {
    pub(crate) bare: bool,
    pub(crate) safe: bool,
    pub(crate) restricted: bool,
    pub(crate) print: bool,
    pub(crate) workspace_approved: bool,
    pub(crate) workspace_permissions_approved: bool,
}

impl LaunchMode {
    pub(crate) fn setting_sources(self, sources: InstructionSources) -> InstructionSources {
        if self.restricted {
            InstructionSources::default()
        } else {
            sources
        }
    }

    fn trusts_workspace_hooks(self, cwd: &Path, config: Option<&Path>) -> bool {
        if self.bare || self.safe || self.restricted {
            return false;
        }
        if self.print || self.workspace_approved {
            return true;
        }
        workspace_trusted(cwd, config)
    }

    fn trusts_workspace_permissions(self, cwd: &Path, config: Option<&Path>) -> bool {
        !self.safe
            && !self.restricted
            && (self.workspace_permissions_approved || workspace_permissions_trusted(cwd, config))
    }
}

impl Settings {
    pub fn load(
        cwd: &Path,
        user: Option<&Path>,
        sources: InstructionSources,
        explicit: Option<(OsString, Map<String, Value>)>,
    ) -> Result<Self, String> {
        Self::load_with_managed(cwd, user, sources, explicit, Path::new(managed::DIRECTORY))
    }

    pub(crate) fn load_with_managed(
        cwd: &Path,
        user: Option<&Path>,
        sources: InstructionSources,
        explicit: Option<(OsString, Map<String, Value>)>,
        directory: &Path,
    ) -> Result<Self, String> {
        let managed_plugins = managed::PluginPolicy::read(directory)
            .map_err(|error| format!("Cannot read managed settings: {error}"))?;
        Self::load_with_policy(cwd, user, sources, explicit, managed_plugins)
    }

    pub(crate) fn load_with_policy(
        cwd: &Path,
        user: Option<&Path>,
        sources: InstructionSources,
        explicit: Option<(OsString, Map<String, Value>)>,
        managed_plugins: managed::PluginPolicy,
    ) -> Result<Self, String> {
        Self::load_for_launch(
            cwd,
            user,
            sources,
            explicit,
            managed_plugins,
            LaunchMode::default(),
        )
    }

    pub(crate) fn load_for_launch(
        cwd: &Path,
        user: Option<&Path>,
        sources: InstructionSources,
        explicit: Option<(OsString, Map<String, Value>)>,
        managed_plugins: managed::PluginPolicy,
        mode: LaunchMode,
    ) -> Result<Self, String> {
        let sources = mode.setting_sources(sources);
        let local = sources
            .local
            .then(|| local::LocalSettings::for_workspace(cwd));
        let trusted_workspace_hooks = mode.trusts_workspace_hooks(cwd, user);
        let directories = DirectorySettings::with_workspace_hook_trust(trusted_workspace_hooks);
        let model_environment_sources = model_environment::Sources::new(
            file_layers(cwd, user, sources, local.as_ref()),
            explicit.as_ref(),
            managed_plugins.configuration().0,
            directories.config_files.clone(),
        );
        let mut permission_files = PermissionFiles::new(cwd, user, sources, local.clone());
        permission_files.config_files = directories.config_files.clone();
        if !mode.safe && !mode.restricted {
            permission_files.set_workspace_trust(
                mode.trusts_workspace_permissions(cwd, user),
                mode.print || mode.workspace_approved || workspace_trusted(cwd, user),
                user,
            );
        }
        let mut settings = Self {
            mode,
            trusted_workspace_hooks,
            gateway_directory: cwd.to_owned(),
            model_environment_sources: Some(Arc::new(model_environment_sources)),
            permission_files,
            directories,
            managed_plugins,
            ..Self::default()
        };
        if mode.restricted {
            Arc::get_mut(&mut settings.permissions)
                .expect("settings are assembled before sharing their permissions")
                .restrict_file_tools_to_workspace(cwd.to_owned());
        }
        if mode.bare {
            settings.directories.configure_hooks(
                &Map::from_iter([("disableAllHooks".into(), Value::Bool(true))]),
                true,
                cwd,
            );
        }
        if mode.safe
            || settings
                .managed_plugins
                .locks(managed::Customization::Hooks)
        {
            settings.directories.lock_settings_hooks();
        }
        for entry in file_layers(cwd, user, sources, local.as_ref()) {
            settings.load_file_layer(cwd, entry)?;
        }
        settings.workspace_model_layers =
            settings.personal_layer.map_or(0, |index| index + 1)..settings.layers.len();
        if let Some(index) = settings.personal_layer
            && let Some(value) = env_text(&settings.layers[index], crate::code_mode::ENV)
        {
            settings.code_mode_sources.user = Some(value.to_owned());
        }
        if let Some((argument, layer)) = explicit {
            settings.load_flag_layer(cwd, &argument, layer)?;
        }
        let unmanaged_layers = settings.layers.len();
        let host_manages_provider = provider_managed_by_host();
        let managed_layers = settings.load_managed_layers(cwd, host_manages_provider)?;
        let (unmanaged, managed) = settings.layers.split_at(unmanaged_layers);
        settings.directories.config_files.configure_dialog_expiry(
            user.filter(|_| sources.user)
                .map(crate::paths::user_settings_path),
            settings.flag_settings.as_ref(),
            &managed_layers,
        );
        settings.directories.config_files.configure_inbound(
            file_layers(cwd, user, sources, local.as_ref()),
            settings.flag_settings.as_ref(),
            &managed_layers,
        );
        settings.model_policy = Arc::new(ModelPolicy::from_layers(unmanaged, managed));
        settings.version_policy = crate::updates::VersionPolicy::from_managed_layers(managed);
        settings.model_overrides = collect_model_overrides(managed).unwrap_or_else(|| {
            if !host_manages_provider
                && managed
                    .iter()
                    .any(|layer| layer.get("availableModels").is_some_and(Value::is_array))
            {
                BTreeMap::new()
            } else {
                collect_model_overrides(unmanaged).unwrap_or_default()
            }
        });
        settings.configure_credential_helpers(cwd, unmanaged_layers);
        settings.directories.local = local;
        settings
            .permissions
            .set_classify_all_shell(settings.auto_mode_policy(None).classify_all_shell);
        settings
            .permissions
            .set_isolate_peer_machines(settings.isolate_peer_machines);
        settings.permissions.set_skip_critical_removal_in_bypass(
            std::env::var("CLAUDE_CODE_EVEN_MORE_DANGEROUSLY_SKIP_PERMISSIONS")
                .ok()
                .as_deref()
                == Some("1"),
        );
        settings
            .permissions
            .set_job_dir(std::env::var_os("CLAUDE_JOB_DIR").as_deref().map(Path::new));
        if sources.user && user.is_some() {
            settings.apply_legacy_global_settings(user);
        }
        Ok(settings)
    }

    fn load_file_layer(&mut self, cwd: &Path, entry: SettingsLayer<'_>) -> Result<(), String> {
        let label = tui::safe_text(&entry.path.to_string_lossy());
        let file = match self.directories.config_files.load(&entry.path, entry.root) {
            Ok(file) => file,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(format!("cannot read settings {label}: {error}")),
        };
        match file {
            Some(layer) => self.apply_file_layer(cwd, &entry, layer, &label),
            None => {
                self.invalid_settings = true;
                eprintln!("noa-code: Ignoring invalid settings JSON in {label}");
                Ok(())
            }
        }
    }

    fn apply_file_layer(
        &mut self,
        cwd: &Path,
        entry: &SettingsLayer<'_>,
        mut layer: Map<String, Value>,
        label: &str,
    ) -> Result<(), String> {
        let SettingsLayer {
            source,
            ref path,
            root,
            personal_file: remembered,
        } = *entry;
        self.note_file_layer_switches(source, root, &mut layer);
        let source_dir = if root.is_some() {
            cwd
        } else {
            path.parent().expect("settings file parent")
        };
        let approved = if root.is_some() {
            self.permission_files
                .approvals(path, &layer, remembered)
                .unwrap_or_else(|error| {
                    eprintln!("noa-code: cannot restore permissions from {label}: {error}");
                    Map::new()
                })
        } else {
            Map::new()
        };
        let workspace_grants =
            root.is_some_and(|root| self.permission_files.grants_workspace_settings(root, path));
        let active = FilePermissions::compile_with_workspace_grants(
            cwd,
            source_dir,
            root.is_some(),
            &layer,
            &approved,
            workspace_grants,
        )
        .map_err(|error| format!("{label}: {error}"))?;
        let approved_mode = approved
            .get("defaultMode")
            .filter(|mode| {
                layer
                    .get("permissions")
                    .and_then(|permissions| permissions.get("defaultMode"))
                    == Some(*mode)
            })
            .cloned();
        self.permissions
            .replace_file_permissions(path.to_owned(), active);
        if layer.contains_key("enabledPlugins") {
            self.collect_plugins(
                &layer,
                root.is_some()
                    && !remembered.is_some_and(|local| local.check_personal_file().is_ok()),
            );
        }
        self.collect_marketplaces(
            &layer,
            root.is_some() && !remembered.is_some_and(|local| local.check_personal_file().is_ok()),
        );
        if workspace_grants {
            self.permission_rules_summary.extend(
                workspace_permission_entries(&layer, "allow")
                    .map(|rule| format!("{label} · allow · {}", tui::safe_text(rule))),
            );
        } else if self.mode.print
            && root.is_some()
            && !self.managed_plugins.only_managed_permission_rules()
        {
            warn_unapproved_permissions(&layer, &approved, label);
        }
        self.configure_setting_hooks(
            &layer,
            source_dir,
            root.is_some(),
            (hook_source_label(source), Some(path)),
        );
        self.push(cwd, source_dir, root.is_some(), layer, label)?;
        if approved_mode.as_ref().is_some_and(|mode| mode == "auto") {
            let mode_setting = serde_json::json!({"permissions":{"defaultMode":"auto"}});
            Arc::get_mut(&mut self.permissions)
                .expect("settings are assembled before sharing")
                .add_settings(cwd, source_dir, false, mode_setting.as_object().unwrap())
                .map_err(|error| format!("{label}: {error}"))?;
        }
        Ok(())
    }

    fn note_file_layer_switches(
        &mut self,
        source: &str,
        root: Option<&Path>,
        layer: &mut Map<String, Value>,
    ) {
        if source == "projectSettings" {
            layer.remove(USE_AUTO_MODE_DURING_PLAN);
        }
        if source == "userSettings" && is_true(layer, SKIP_AUTO_PERMISSION_PROMPT) {
            self.skip_auto_permission_prompt = true;
        }
        if matches!(source, "userSettings" | "localSettings")
            && is_true(layer, SKIP_DANGEROUS_MODE_PERMISSION_PROMPT)
        {
            self.skip_dangerous_mode_permission_prompt = true;
        }
        if source == "userSettings" && is_true(layer, SKIP_DANGEROUS_MODE_PERMISSION_PROMPT) {
            self.skip_dangerous_mode_permission_prompt_background = true;
        }
        if source == "userSettings"
            && env_text(layer, DISABLE_BG_STABLE_PATH_ENV).is_some_and(enabled_switch)
        {
            self.disable_bg_stable_path = true;
        }
        if root.is_some() {
            layer.remove(QUESTION_TIMEOUT);
            layer.remove(VIM_INSERT_REMAPS);
        }
        if root.is_none() {
            self.personal_layer = Some(self.layers.len());
            self.personal_setup_offer_dismissed.store(
                is_true(layer, AUTO_MODE_SETUP_OFFER_DISMISSED),
                Ordering::Relaxed,
            );
            managed::collect_plugin_options(&mut self.plugin_configs, layer);
        }
    }

    fn load_flag_layer(
        &mut self,
        cwd: &Path,
        argument: &OsString,
        layer: Map<String, Value>,
    ) -> Result<(), String> {
        if let Some(value) = env_text(&layer, crate::code_mode::ENV) {
            self.code_mode_sources.flag = Some(value.to_owned());
        }
        let path = Path::new(argument);
        let source_dir = if path.is_absolute() {
            path.parent().expect("settings file parent")
        } else {
            cwd
        };
        self.collect_plugins(&layer, false);
        self.collect_marketplaces(&layer, false);
        self.flag_auto_mode = layer.get("autoMode").cloned();
        self.flag_fast_mode = layer.get("fastMode").and_then(Value::as_bool);
        if is_true(&layer, SKIP_DANGEROUS_MODE_PERMISSION_PROMPT) {
            self.skip_dangerous_mode_permission_prompt = true;
        }
        let settings_file = path.is_absolute().then(|| path.to_owned());
        self.configure_setting_hooks(
            &layer,
            source_dir,
            false,
            ("Command line (--settings)", settings_file.as_deref()),
        );
        self.flag_settings = Some(config_changes::FlagLayer {
            directory: source_dir.to_owned(),
            values: Arc::new(layer.clone()),
            path: settings_file,
        });
        self.permissions.set_explicit_permissions(
            FilePermissions::compile(cwd, source_dir, false, &layer, &Map::new())
                .map_err(|error| format!("--settings: {error}"))?,
        );
        self.push(cwd, source_dir, false, layer, "--settings")
    }

    fn load_managed_layers(
        &mut self,
        cwd: &Path,
        host_manages_provider: bool,
    ) -> Result<Arc<[Map<String, Value>]>, String> {
        self.managed_plugins
            .apply_permissions(cwd, &self.permissions)
            .map_err(|error| format!("managed settings: {error}"))?;
        let (directory, managed_layers) = self.managed_plugins.configuration();
        self.permission_files
            .replace_managed_summary(&managed_layers);
        let directory = directory.to_owned();
        for managed in managed_layers.iter() {
            let mut layer = managed.clone();
            for key in [
                "hooks",
                "disableAllHooks",
                "disableSkillShellExecution",
                "allowedHttpHookUrls",
                "httpHookAllowedEnvVars",
            ] {
                layer.remove(key);
            }
            if host_manages_provider {
                remove_managed_model_pins(&mut layer);
            }
            if is_true(&layer, SKIP_AUTO_PERMISSION_PROMPT) {
                self.skip_auto_permission_prompt = true;
            }
            if is_true(&layer, SKIP_DANGEROUS_MODE_PERMISSION_PROMPT) {
                self.skip_dangerous_mode_permission_prompt = true;
                self.skip_dangerous_mode_permission_prompt_background = true;
            }
            if env_text(&layer, DISABLE_BG_STABLE_PATH_ENV).is_some_and(enabled_switch) {
                self.disable_bg_stable_path = true;
            }
            if let Some(value) = env_text(&layer, crate::code_mode::ENV)
                && (value.trim() == "0" || self.code_mode_sources.managed.as_deref() != Some("0"))
            {
                self.code_mode_sources.managed = Some(value.to_owned());
            }
            self.push(cwd, &directory, false, layer, "managed settings")?;
        }
        if !self.mode.bare {
            self.directories
                .configure_managed_hook_policy(&self.managed_plugins);
            for managed in self.managed_plugins.admin_layers() {
                self.directories
                    .configure_managed_hooks(managed, &directory);
            }
        }
        Ok(managed_layers)
    }

    fn configure_credential_helpers(&mut self, cwd: &Path, unmanaged_layers: usize) {
        let helper_ttl_ms = self
            .model_environment(TTL_ENV)
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(DEFAULT_TTL_MS);
        self.api_key_helpers = self
            .layers
            .iter()
            .enumerate()
            .filter_map(|(index, layer)| {
                let command = layer.get("apiKeyHelper")?.as_str().map(str::trim);
                let helper = command
                    .filter(|command| !command.is_empty())
                    .map(|command| Arc::new(ApiKeyHelper::new(command.into(), cwd, helper_ttl_ms)));
                Some((self.workspace_model_layers.contains(&index), helper))
            })
            .collect();
        let headers_ttl_ms = self
            .model_environment(crate::custom_headers_helper::TTL_ENV)
            .as_deref()
            .and_then(noa_code_core::env::number)
            .unwrap_or(crate::custom_headers_helper::DEFAULT_TTL_MS);
        let managed = &self.layers[unmanaged_layers..];
        let managed_custom_headers = managed
            .iter()
            .rev()
            .find_map(|layer| {
                layer
                    .get("env")?
                    .get(crate::providers::ANTHROPIC_CUSTOM_HEADERS)?
                    .as_str()
            })
            .is_some_and(|value| !value.trim().is_empty());
        let helper_layers = if managed_custom_headers {
            managed
        } else {
            self.layers.as_slice()
        };
        self.custom_headers_helper = helper_layers
            .iter()
            .filter_map(|layer| layer.get(crate::custom_headers_helper::SETTING)?.as_str())
            .map(str::trim)
            .rfind(|command| !command.is_empty())
            .map(|command| {
                Arc::new(crate::custom_headers_helper::CustomHeadersHelper::new(
                    command.into(),
                    cwd,
                    headers_ttl_ms,
                ))
            });
    }

    pub(crate) fn watch_config_changes(
        &self,
        cwd: &Path,
        user: Option<&Path>,
        sources: InstructionSources,
        context: Option<&noa_code_tools::ContextFiles>,
    ) -> Option<config_changes::Watch> {
        if self.mode.bare || self.mode.safe {
            return None;
        }
        Some(
            self.directories.config_files.start(
                cwd,
                file_layers(
                    cwd,
                    user,
                    self.mode.setting_sources(sources),
                    self.directories.local.as_ref(),
                )
                .map(|layer| {
                    let trusted_hooks = layer.root.is_none() || self.trusted_workspace_hooks;
                    (layer, trusted_hooks)
                }),
                (self.managed_plugins.clone(), self.flag_settings.clone()),
                self.directories.clone(),
                (self.permissions.clone(), self.permission_files.clone()),
                context.cloned(),
            ),
        )
    }

    pub(crate) fn config_files(&self) -> ConfigFiles {
        self.directories.config_files.clone()
    }
}

fn warn_unapproved_permissions(
    layer: &Map<String, Value>,
    approved: &Map<String, Value>,
    label: &str,
) {
    let mut dropped = Vec::new();
    for key in ["allow", "additionalDirectories"] {
        if workspace_permission_entries(layer, key).any(|entry| {
            !approved
                .get(key)
                .and_then(Value::as_array)
                .is_some_and(|values| values.iter().any(|value| value.as_str() == Some(entry)))
        }) {
            dropped.push(format!("permissions.{key}"));
        }
    }
    if !dropped.is_empty() {
        eprintln!(
            "noa-code: Ignoring unapproved {} in {label}. This workspace has not been trusted for project permissions.",
            dropped.join(" and "),
        );
    }
}
