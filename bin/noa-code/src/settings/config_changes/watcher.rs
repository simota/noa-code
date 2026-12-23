use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noa_code_tools::{ContextFiles, PermissionRules};
use serde_json::json;

use crate::configured_hooks::ConfiguredHook;
use crate::sdk_hooks::{CONFIG_CHANGE, configured_hook_output};
use crate::settings::directory::HookLayer;
use crate::settings::directory::watch::Stamp;
use crate::settings::layer_sources::hook_source_label;
use crate::settings::{DirectorySettings, PermissionFiles, SettingsLayer, managed};

use super::live_values::{DialogLayer, StyleLayers, inbound_value, managed_style, output_style};
use super::source::Source;
use super::{Entry, Files, FlagLayer, POLICY, Watch};

const SKILLS: &str = "skills";

fn skill_stamps(context: &ContextFiles) -> BTreeMap<PathBuf, Stamp> {
    context
        .watched_skill_paths()
        .into_iter()
        .filter_map(|path| Stamp::at(&path).ok().flatten().map(|stamp| (path, stamp)))
        .collect()
}

fn policy_stamps(directory: &Path) -> io::Result<BTreeMap<PathBuf, Stamp>> {
    let mut stamps = BTreeMap::new();
    if !directory.as_os_str().is_empty() {
        for path in managed::layer_paths(directory)? {
            if let Some(stamp) = Stamp::at(&path)? {
                stamps.insert(path, stamp);
            }
        }
    }
    Ok(stamps)
}

impl Files {
    pub(in crate::settings) fn start<'a>(
        &self,
        cwd: &Path,
        layers: impl Iterator<Item = (SettingsLayer<'a>, bool)>,
        (policy, flag): (managed::PluginPolicy, Option<FlagLayer>),
        directories: DirectorySettings,
        (permissions, permission_files): (Arc<PermissionRules>, PermissionFiles),
        context: Option<ContextFiles>,
    ) -> Watch {
        let files: Vec<_> = layers
            .map(|(layer, trusted_hooks)| Source {
                path: layer.path,
                root: layer.root.map(Path::to_owned),
                trusted_hooks,
                name: match layer.source {
                    "userSettings" => "user_settings",
                    "projectSettings" => "project_settings",
                    "localSettings" => "local_settings",
                    _ => unreachable!("watched settings source"),
                },
            })
            .collect();
        let (managed_dir, managed_layers) = policy.configuration();
        {
            let mut state = self.0.lock().expect("configuration watcher");
            state.commands = directories.has_turn_hooks(CONFIG_CHANGE);
            state.styles = Some(StyleLayers {
                files: files.iter().map(|source| source.path.clone()).collect(),
                flag: flag.as_ref().and_then(|layer| output_style(&layer.values)),
                managed: managed_style(&managed_layers),
            });
        }
        let managed_dir = managed_dir.to_owned();
        let policy_files = policy_stamps(&managed_dir).unwrap_or_default();
        let mut skill_files = BTreeMap::new();
        if let Some(context) = &context {
            context.watch_skill_reloads(self.has_skill_hooks(&directories));
            skill_files = skill_stamps(context);
        }
        let watcher = Watcher {
            state: self.clone(),
            cwd: cwd.to_owned(),
            files,
            flag,
            policy,
            managed_dir,
            policy_files,
            directories,
            permissions,
            permission_files,
            context,
            skill_files,
        };
        Watch(tokio::spawn(watcher.run()))
    }

    fn has_skill_hooks(&self, directories: &DirectorySettings) -> bool {
        directories
            .turn_hooks(CONFIG_CHANGE, SKILLS)
            .any(|hook| hook.enabled())
            || !directories.hooks_disabled()
                && self
                    .0
                    .lock()
                    .expect("configuration watcher")
                    .sdk
                    .as_ref()
                    .is_some_and(|(hooks, _)| hooks.has_skill_config_change())
    }

    async fn reload_skills(
        &self,
        directories: &DirectorySettings,
        cwd: &Path,
        context: &ContextFiles,
        previous: &mut BTreeMap<PathBuf, Stamp>,
    ) {
        if self.has_skill_hooks(directories) {
            context.protect_skill_reloads();
        }
        let next = skill_stamps(context);
        let changed: BTreeSet<_> = previous
            .keys()
            .chain(next.keys())
            .filter(|path| previous.get(*path) != next.get(*path))
            .cloned()
            .collect();
        let mut updates = Vec::new();
        for path in changed {
            let stamp = next.get(&path);
            if !Stamp::at(&path).is_ok_and(|current| current.as_ref() == stamp) {
                if stamp.is_none() {
                    previous.remove(&path);
                }
                continue;
            }
            let update = context.prepare_skill_reload(path.clone());
            let blocked = self.run_hooks(directories, cwd, &path, SKILLS).await;
            if !Stamp::at(&path).is_ok_and(|current| current.as_ref() == stamp) {
                continue;
            }
            if let Some(stamp) = stamp {
                previous.insert(path.clone(), stamp.clone());
            } else {
                previous.remove(&path);
            }
            if !blocked {
                updates.push((path, stamp.cloned(), update));
            }
        }
        context.apply_skill_reloads(
            updates
                .into_iter()
                .filter_map(|(path, stamp, update)| {
                    Stamp::at(&path)
                        .is_ok_and(|current| current == stamp)
                        .then_some(update)
                })
                .collect(),
        );
    }

    fn changed(&self, source: &Source, stamp: &Option<Stamp>) -> bool {
        self.0
            .lock()
            .expect("configuration watcher")
            .entries
            .get(&source.path)
            .is_none_or(|entry| entry.seen != *stamp)
    }

    fn apply_hooks(
        &self,
        directories: &DirectorySettings,
        cwd: &Path,
        files: &[Source],
        flag: Option<&FlagLayer>,
        policy: &managed::PluginPolicy,
    ) {
        let ordinary: Vec<_> = {
            let state = self.0.lock().expect("configuration watcher");
            files
                .iter()
                .filter_map(|source| {
                    let values = state.entries.get(&source.path)?.layer.clone()?;
                    let directory = if source.root.is_none() {
                        source.path.parent().expect("settings directory")
                    } else {
                        cwd
                    };
                    Some(HookLayer {
                        values,
                        directory,
                        trusted: source.trusted_hooks,
                        source: (hook_source_label(source.name), Some(&source.path)),
                    })
                })
                .chain(flag.map(|layer| HookLayer {
                    values: layer.values.clone(),
                    directory: &layer.directory,
                    trusted: true,
                    source: ("Command line (--settings)", layer.path.as_deref()),
                }))
                .collect()
        };
        directories.replace_hook_settings(cwd, &ordinary, policy);
        self.0.lock().expect("configuration watcher").commands =
            directories.has_turn_hooks(CONFIG_CHANGE);
    }

    fn run_hooks<'a>(
        &self,
        directories: &'a DirectorySettings,
        cwd: &'a Path,
        path: &Path,
        source: &'static str,
    ) -> impl Future<Output = bool> + use<'a> {
        let sdk = if directories.hooks_disabled() {
            None
        } else {
            self.0.lock().expect("configuration watcher").sdk.clone()
        };
        let commands: Vec<_> = directories
            .turn_hooks(CONFIG_CHANGE, source)
            .filter(ConfiguredHook::enabled)
            .collect();
        let path = path.to_owned();
        async move {
            if sdk.is_none() && commands.is_empty() {
                return false;
            }
            let Some(mut input) = directories.config_change_input(cwd) else {
                return false;
            };
            input["hook_event_name"] = json!(CONFIG_CHANGE);
            input["source"] = json!(source);
            input["file_path"] = json!(path);
            let encoded: Arc<str> = format!("{input}\n").into();
            let command_results =
                futures_util::future::join_all(commands.into_iter().map(|hook| {
                    let encoded = encoded.clone();
                    async move {
                        match configured_hook_output(cwd, false, &hook, encoded, CONFIG_CHANGE)
                            .await
                        {
                            Some(Ok(output)) => {
                                output["async"] != true && output["decision"] == "block"
                            }
                            Some(Err(_)) => hook.blocks_on_failure(),
                            None => false,
                        }
                    }
                }));
            let sdk_result = async {
                match sdk {
                    Some((hooks, host)) => hooks.config_change(&host, source, &input).await,
                    None => false,
                }
            };
            let (commands, callback) = tokio::join!(command_results, sdk_result);
            source != POLICY && (callback || commands.into_iter().any(|blocked| blocked))
        }
    }
}

struct Watcher {
    state: Files,
    cwd: PathBuf,
    files: Vec<Source>,
    flag: Option<FlagLayer>,
    policy: managed::PluginPolicy,
    managed_dir: PathBuf,
    policy_files: BTreeMap<PathBuf, Stamp>,
    directories: DirectorySettings,
    permissions: Arc<PermissionRules>,
    permission_files: PermissionFiles,
    context: Option<ContextFiles>,
    skill_files: BTreeMap<PathBuf, Stamp>,
}

impl Watcher {
    async fn run(mut self) {
        let mut ticks = tokio::time::interval(Duration::from_millis(100));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            self.state.0.lock().expect("configuration watcher").commands =
                self.directories.has_turn_hooks(CONFIG_CHANGE);
            for source in &self.files {
                self.reload_file(source).await;
            }
            self.reload_policy().await;
            if let Some(context) = &self.context {
                self.state
                    .reload_skills(&self.directories, &self.cwd, context, &mut self.skill_files)
                    .await;
            }
        }
    }

    async fn reload_file(&self, source: &Source) {
        let Ok(stamp) = Stamp::at(&source.path) else {
            return;
        };
        if !self.state.changed(source, &stamp) {
            return;
        }
        let layer = source.read(&stamp);
        let blocked = self
            .state
            .run_hooks(&self.directories, &self.cwd, &source.path, source.name)
            .await;
        let mut state = self.state.0.lock().expect("configuration watcher");
        if !Stamp::at(&source.path).is_ok_and(|current| current == stamp)
            || state
                .entries
                .get(&source.path)
                .is_some_and(|entry| entry.seen == stamp)
        {
            return;
        }
        let entry = state.entries.entry(source.path.clone()).or_insert(Entry {
            seen: None,
            layer: None,
            blocked: false,
        });
        entry.seen = stamp;
        entry.blocked = blocked;
        if !blocked
            && let Ok(layer) = layer
            && source
                .apply_permissions(
                    &self.cwd,
                    &self.permissions,
                    &self.permission_files,
                    self.directories.local.as_ref(),
                    layer.as_deref(),
                )
                .is_ok()
        {
            let hooks_changed = source.hooks_changed(entry.layer.as_deref(), layer.as_deref());
            entry.layer = layer;
            drop(state);
            if hooks_changed {
                self.state.apply_hooks(
                    &self.directories,
                    &self.cwd,
                    &self.files,
                    self.flag.as_ref(),
                    &self.policy,
                );
            }
        }
    }

    async fn reload_policy(&mut self) {
        let helper_refreshed = managed::policy_helper_due()
            && tokio::task::spawn_blocking(managed::refresh_policy_helpers)
                .await
                .unwrap_or(false);
        if let Ok(next) = policy_stamps(&self.managed_dir)
            && (next != self.policy_files || helper_refreshed)
        {
            let paths: BTreeSet<_> = self.policy_files.keys().chain(next.keys()).collect();
            let audits: Vec<_> = paths
                .into_iter()
                .filter(|path| self.policy_files.get(*path) != next.get(*path))
                .map(|path| {
                    self.state
                        .run_hooks(&self.directories, &self.cwd, path, POLICY)
                })
                .collect();
            if let Ok(layers) = managed::layers(&self.managed_dir)
                && policy_stamps(&self.managed_dir).is_ok_and(|current| current == next)
            {
                self.policy = self.policy.with_admin_layers(layers);
                let (_, layers) = self.policy.configuration();
                let style = managed_style(&layers);
                match self.policy.apply_permissions(&self.cwd, &self.permissions) {
                    Ok(()) => {
                        self.permission_files.replace_managed_summary(&layers);
                    }
                    Err(error) => {
                        eprintln!("noa-code: Cannot reload managed permissions: {error}")
                    }
                }
                self.state.apply_hooks(
                    &self.directories,
                    &self.cwd,
                    &self.files,
                    self.flag.as_ref(),
                    &self.policy,
                );
                let mut state = self.state.0.lock().expect("configuration watcher");
                state.styles.as_mut().expect("watched styles").managed = style;
                state.dialog.managed = DialogLayer::from_layers(layers.iter());
                state.inbound.managed = layers.iter().rev().find_map(inbound_value);
            }
            for audit in audits {
                audit.await;
            }
            self.policy_files = next;
        }
    }
}
