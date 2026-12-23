use std::io;
use std::path::Path;
use std::sync::{Arc, RwLock};

use noa_code_tools::SkillHooks;
use serde_json::{Map, Value, json};

use crate::configured_hooks::{ConfiguredHook, HookRuntime};
use crate::managed_sessions;
use crate::sdk_hooks::{STOP, SUBAGENT_STOP};

use super::DirectorySettings;
use super::hook_commands::{HookCommands, fits_skill_hook_budget};
use super::hook_settings::{
    HookLayer, HookRegistration, HookSettings, PluginHooks, RegisteredSkillHooks,
};
use super::session_hooks::LiveHooks;

impl DirectorySettings {
    pub fn configure_hooks(
        &mut self,
        layer: &Map<String, Value>,
        trusted: bool,
        source_dir: &Path,
    ) {
        self.configure_named_hooks(layer, trusted, source_dir, ("Settings", Some(source_dir)));
    }

    pub(in crate::settings) fn configure_named_hooks(
        &mut self,
        layer: &Map<String, Value>,
        trusted: bool,
        source_dir: &Path,
        source: (&str, Option<&Path>),
    ) {
        self.configure_hooks_from(layer, trusted, source_dir, false, source);
    }

    pub(in crate::settings) fn configure_managed_hooks(
        &mut self,
        layer: &Map<String, Value>,
        source_dir: &Path,
    ) {
        self.configure_hooks_from(
            layer,
            true,
            source_dir,
            true,
            ("Managed settings", Some(source_dir)),
        );
    }

    pub(in crate::settings) fn configure_managed_hook_policy(
        &self,
        policy: &crate::settings::managed::PluginPolicy,
    ) {
        let mut settings = self.hook_settings.write().expect("hook settings");
        Arc::make_mut(&mut settings).apply_managed_hook_policy(policy);
        settings
            .commands
            .runtime
            .configure_parent_http(policy.applied_parent());
    }

    fn configure_hooks_from(
        &mut self,
        layer: &Map<String, Value>,
        trusted: bool,
        source_dir: &Path,
        managed: bool,
        source: (&str, Option<&Path>),
    ) {
        let mut settings = self.hook_settings.write().expect("hook settings");
        if trusted {
            settings.commands.runtime.add_settings(layer, managed);
        }
        Arc::make_mut(&mut settings).configure(layer, trusted, source_dir, managed, source);
    }

    pub(in crate::settings) fn lock_settings_hooks(&mut self) {
        Arc::make_mut(&mut self.hook_settings.write().expect("hook settings")).locked = true;
    }

    pub(crate) fn status_command(&self) -> Option<Arc<crate::tui::StatusCommand>> {
        if !self.trusted_workspace_skill_hooks {
            return None;
        }
        let settings = self.hook_settings.read().expect("hook settings");
        if settings.managed_disabled {
            return None;
        }
        if let Some(command) = &settings.managed_status_line {
            return command.clone();
        }
        if settings.disabled || settings.managed_only || settings.locked {
            return None;
        }
        settings.status_line.clone()
    }

    pub(crate) fn file_suggestion(&self) -> Option<Arc<crate::file_suggestion::FileSuggestion>> {
        if !self.trusted_workspace_skill_hooks {
            return None;
        }
        let settings = self.hook_settings.read().expect("hook settings");
        if settings.managed_disabled {
            return None;
        }
        if let Some(command) = &settings.managed_file_suggestion {
            return command.clone();
        }
        if settings.disabled || settings.managed_only || settings.locked {
            return None;
        }
        settings.file_suggestion.clone()
    }

    pub(super) fn hook_runtime(&self) -> HookRuntime {
        self.hook_settings
            .read()
            .expect("hook settings")
            .commands
            .runtime
            .clone()
    }

    pub(in crate::settings) fn replace_hook_settings(
        &self,
        cwd: &Path,
        ordinary: &[HookLayer<'_>],
        policy: &crate::settings::managed::PluginPolicy,
    ) {
        let (policy_dir, _) = policy.configuration();
        let managed = policy.admin_layers();
        let mut settings = HookSettings {
            locked: policy.locks(crate::settings::managed::Customization::Hooks),
            commands: HookCommands {
                runtime: self.hook_runtime(),
                ..HookCommands::default()
            },
            ..HookSettings::default()
        };
        for layer in ordinary {
            settings.configure(
                &layer.values,
                layer.trusted,
                layer.directory,
                false,
                layer.source,
            );
        }
        settings.apply_managed_hook_policy(policy);
        for layer in managed.iter() {
            settings.configure(
                layer,
                true,
                policy_dir,
                true,
                ("Managed settings", Some(policy_dir)),
            );
        }
        let before = self.file_watch_configuration();
        {
            let mut active = self.hook_settings.write().expect("hook settings");
            settings.commands.runtime.replace_http_settings(
                ordinary
                    .iter()
                    .filter(|layer| layer.trusted)
                    .map(|layer| (layer.values.as_ref(), false))
                    .chain(managed.iter().map(|layer| (layer, true))),
                policy.applied_parent(),
            );
            *active = Arc::new(settings);
        }
        if self.has_lifecycle_hooks()
            && let Err(error) = self.ensure_hook_session()
        {
            self.directory_notice(format!("cannot prepare session hooks: {error}"));
        }
        self.refresh_changed_watches(cwd, before);
    }

    pub(crate) fn replace_flag_hooks(&self, cwd: &Path, hooks: Value) {
        self.update_live_hooks(cwd, |layers| {
            layers.flag_dir = cwd.to_owned();
            layers.flags = hooks;
        });
    }

    pub(crate) fn replace_agent_hooks(&self, cwd: &Path, hooks: Map<String, Value>) {
        self.update_live_hooks(cwd, |layers| {
            layers.agent_dir = cwd.to_owned();
            layers.agent = hooks;
        });
    }

    pub(crate) fn register_skill_hooks(
        &self,
        skill: &SkillHooks,
        project: &Path,
        watch_cwd: Option<&Path>,
    ) {
        if skill.source == "projectSettings" && !self.trusted_workspace_skill_hooks {
            return;
        }
        let settings = self.hook_settings.read().expect("hook settings");
        if !settings.admits_skill_hooks(skill) {
            return;
        }
        let mut registered = self.skill_hooks.write().expect("skill hooks");
        let mut budget = (0, 0);
        for description in registered
            .iter()
            .filter(|entry| entry.skill.source == skill.source && entry.skill.root == skill.root)
            .flat_map(|entry| &entry.commands.descriptions)
            .filter(|description| !description.completed())
        {
            budget.0 += 1;
            budget.1 += description.matcher.chars().count();
        }
        if let Some(entry) = registered
            .iter()
            .find(|entry| entry.skill.origin == skill.origin)
        {
            let completed: Vec<_> = entry
                .commands
                .descriptions
                .iter()
                .filter(|description| description.completed())
                .collect();
            if fits_skill_hook_budget(budget, completed.iter().copied()) {
                for description in completed {
                    description.rearm();
                }
            }
            return;
        }
        let mut commands = HookCommands {
            runtime: settings.commands.runtime.clone(),
            ..HookCommands::default()
        };
        let layer = Map::from_iter([("hooks".into(), Value::Object(skill.definitions.clone()))]);
        let plugin = skill
            .plugin_options
            .as_ref()
            .map(|options| (skill.root.as_path(), project, options.clone()));
        commands.register(
            &layer,
            &skill.root,
            plugin,
            HookRegistration::Skill,
            (&format!("Skill /{}", skill.name), Some(skill.origin.path())),
        );
        if commands.descriptions.is_empty() {
            return;
        }
        if fits_skill_hook_budget(budget, commands.descriptions.iter()) {
            let refresh_watches = !commands.file_hooks.is_empty();
            registered.push(RegisteredSkillHooks {
                skill: skill.clone(),
                commands,
            });
            drop(registered);
            drop(settings);
            if let Some(cwd) = watch_cwd.filter(|_| refresh_watches && self.session_started()) {
                self.refresh_hook_watches(cwd);
            }
        }
    }

    pub(crate) fn for_subagent_hooks(
        &self,
        parent_cwd: &Path,
        cwd: &Path,
        mut agent: Map<String, Value>,
    ) -> Self {
        let mut directories = self.clone();
        directories.skill_hooks = Arc::default();
        if !self.profile_hooks_enabled() {
            return directories;
        }
        let active = self.live_hooks.read().expect("live hooks");
        if active.agent.is_empty() && agent.is_empty() {
            return directories;
        }
        if let Some(Value::Array(groups)) = agent.remove(STOP) {
            let mut stop = match agent.remove(SUBAGENT_STOP) {
                Some(Value::Array(groups)) => groups,
                _ => Vec::new(),
            };
            stop.extend(groups.into_iter().filter_map(|group| {
                let Value::Object(mut group) = group else {
                    return None;
                };
                group.remove("matcher");
                Some(Value::Object(group))
            }));
            agent.insert(SUBAGENT_STOP.into(), Value::Array(stop));
        }
        let live = LiveHooks {
            flags: active.flags.clone(),
            flag_dir: parent_cwd.to_owned(),
            agent,
            agent_dir: cwd.to_owned(),
            ..LiveHooks::default()
        };
        directories.live_hooks = Arc::new(RwLock::new(live));
        directories
    }

    pub(crate) fn profile_hooks_enabled(&self) -> bool {
        let settings = self.hook_settings.read().expect("hook settings");
        !settings.disabled() && !settings.locked && !settings.managed_only
    }

    pub(crate) fn set_main_agent_prefix(&self, prefix: String) {
        let mut update = self.system_update.write().expect("system prompt update");
        if update.defer_main_agent_prefix {
            update.pending_main_agent_prefix = Some(prefix);
        } else {
            update.main_agent_prefix = Some(prefix);
        }
    }

    pub(crate) fn awaiting_main_agent_compaction(&self) -> bool {
        self.system_update
            .read()
            .expect("system prompt update")
            .defer_main_agent_prefix
    }

    pub(crate) fn promote_main_agent_prefix(&self) {
        let mut update = self.system_update.write().expect("system prompt update");
        update.defer_main_agent_prefix = false;
        if let Some(prefix) = update.pending_main_agent_prefix.take() {
            update.main_agent_prefix = Some(prefix);
        }
    }

    fn update_live_hooks(&self, cwd: &Path, update: impl FnOnce(&mut LiveHooks)) {
        let defer_hooks = {
            let settings = self.hook_settings.read().expect("hook settings");
            settings.disabled() || settings.locked
        };
        if defer_hooks {
            return;
        }
        let before = self.file_watch_configuration();
        {
            let mut active = self.live_hooks.write().expect("live hooks");
            update(&mut active);
            active.compiled = None;
        }
        self.refresh_changed_watches(cwd, before);
    }

    fn file_watch_configuration(&self) -> (bool, Vec<(String, ConfiguredHook)>) {
        (
            self.hooks_disabled(),
            self.matching_hooks(|hooks| &hooks.file_hooks, |_| true)
                .collect(),
        )
    }

    fn refresh_changed_watches(&self, cwd: &Path, before: (bool, Vec<(String, ConfiguredHook)>)) {
        if self.session_started() && self.file_watch_configuration() != before {
            self.refresh_hook_watches(self.shell_directory().as_deref().unwrap_or(cwd));
        }
    }

    fn session_started(&self) -> bool {
        !self.current.lock().expect("hook session").id.is_empty()
    }

    pub fn set_plugin_hooks(
        &self,
        plugins: &[noa_code_tools::LocalPlugin],
        project: &Path,
    ) -> bool {
        self.register_plugin_hooks(plugins.iter(), project)
    }

    pub(crate) fn set_eval_plugin_hooks(
        &self,
        plugins: &[noa_code_tools::LocalPlugin],
        evaluated: &[noa_code_tools::LocalPlugin],
        project: &Path,
    ) {
        self.hook_runtime().isolate_eval_environment();
        self.register_plugin_hooks(plugins.iter().chain(evaluated), project);
    }

    fn register_plugin_hooks<'a>(
        &self,
        plugins: impl Iterator<Item = &'a noa_code_tools::LocalPlugin>,
        project: &Path,
    ) -> bool {
        let runtime = self.hook_runtime();
        let commands: Vec<_> = plugins
            .filter(|plugin| !plugin.hooks().is_empty())
            .map(|plugin| {
                let mut commands = HookCommands {
                    runtime: runtime.clone(),
                    ..HookCommands::default()
                };
                let layer = json!({"hooks":plugin.hooks()});
                commands.register(
                    layer.as_object().expect("plugin hook layer"),
                    plugin.root(),
                    Some((
                        plugin.root(),
                        project,
                        Arc::new(plugin.user_config_strings()),
                    )),
                    HookRegistration::Plugin(plugin.name()),
                    (
                        &format!("Plugin {}", plugin.id().unwrap_or_else(|| plugin.name())),
                        Some(plugin.root()),
                    ),
                );
                PluginHooks {
                    id: plugin.id().map(str::to_owned),
                    commands,
                }
            })
            .collect();
        let mut active = self.plugin_hooks.write().expect("plugin hooks");
        let refresh_watches = active
            .iter()
            .chain(&commands)
            .any(|hooks| !hooks.commands.file_hooks.is_empty());
        *active = commands;
        refresh_watches
    }

    pub fn refresh_hook_watches(&self, cwd: &Path) {
        let previous_input = {
            let mut session = self.current.lock().expect("hook session");
            session.generation = session.generation.wrapping_add(1);
            session.watch.rebase()
        };
        let mut input = self.start_input(cwd);
        for field in ["permission_mode", "agent_type", "effort"] {
            if let Some(value) = previous_input.get(field) {
                input[field] = value.clone();
            }
        }
        self.configure_file_watches(cwd, &input, None, None);
    }

    pub fn ensure_hook_session(&self) -> io::Result<String> {
        let runtime = self.hook_runtime();
        let mut session = self.current.lock().expect("hook session");
        if session.id.is_empty() {
            session.id = match self.shell_environment.session_id().current() {
                Some(existing) => existing,
                None => managed_sessions::random_session_id()?,
            };
            self.shell_environment.session_id().set(Some(&session.id));
            runtime.bind_hook_session(Some(&session.id));
        }
        Ok(session.id.clone())
    }

    pub(super) fn any_hooks(&self, predicate: impl Fn(&HookCommands) -> bool) -> bool {
        let settings = self.hook_settings.read().expect("hook settings");
        if settings.managed_disabled {
            return false;
        }
        if settings.disabled && !settings.managed_only {
            return predicate(&settings.managed);
        }
        let mut live = self.live_hooks.write().expect("live hooks");
        let commands = if settings.managed_only {
            &settings.managed
        } else {
            live.commands(&settings)
        };
        predicate(commands)
            || self
                .plugin_hooks
                .read()
                .expect("plugin hooks")
                .iter()
                .any(|plugin| settings.admits_plugin_hooks(plugin) && predicate(&plugin.commands))
            || self
                .skill_hooks
                .read()
                .expect("skill hooks")
                .iter()
                .any(|entry| {
                    settings.admits_skill_hooks(&entry.skill) && predicate(&entry.commands)
                })
    }

    pub(super) fn matching_hooks<T: Clone>(
        &self,
        entries: impl Fn(&HookCommands) -> &[T],
        matches: impl Fn(&T) -> bool,
    ) -> std::vec::IntoIter<T> {
        let settings = self.hook_settings.read().expect("hook settings");
        if settings.managed_disabled {
            return Vec::new().into_iter();
        }
        if settings.disabled && !settings.managed_only {
            return entries(&settings.managed)
                .iter()
                .filter(|entry| matches(entry))
                .cloned()
                .collect::<Vec<_>>()
                .into_iter();
        }
        let mut live = self.live_hooks.write().expect("live hooks");
        let commands = if settings.managed_only {
            &settings.managed
        } else {
            live.commands(&settings)
        };
        let plugins = self.plugin_hooks.read().expect("plugin hooks");
        let skills = self.skill_hooks.read().expect("skill hooks");
        entries(commands)
            .iter()
            .chain(
                plugins
                    .iter()
                    .filter(|plugin| settings.admits_plugin_hooks(plugin))
                    .flat_map(|plugin| entries(&plugin.commands)),
            )
            .chain(
                skills
                    .iter()
                    .filter(|entry| settings.admits_skill_hooks(&entry.skill))
                    .flat_map(|entry| entries(&entry.commands)),
            )
            .filter(|entry| matches(entry))
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
    }
}
