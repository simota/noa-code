use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::configured_hooks::{ConfiguredHook, HookDescription};
use crate::mcp::elicitation;
use crate::mcp::sdk::Host;
use crate::sdk_hooks::{
    CWD_CHANGED, CompactEvent, DIRECTORY_ADDED, FILE_CHANGED, Hooks, PROMPT, PROMPT_EXPANSION,
    SESSION_END, SESSION_START, SETUP, STOP_FAILURE, StartSource, ToolEvent,
};
use crate::task_hooks::Event as TaskEvent;
use crate::worktree::hooks::Event as WorktreeEvent;

use super::{ConfiguredToolHook, DirectorySettings, TURN_HOOK_EVENTS, watch};

impl DirectorySettings {
    pub(crate) fn hook_events() -> impl Iterator<Item = &'static str> {
        [
            DIRECTORY_ADDED,
            SETUP,
            elicitation::EVENT,
            elicitation::RESULT,
            SESSION_START,
            SESSION_END,
            CWD_CHANGED,
            FILE_CHANGED,
            CompactEvent::Before.name(),
            CompactEvent::After.name(),
        ]
        .into_iter()
        .chain(TURN_HOOK_EVENTS.iter().copied())
        .chain(TaskEvent::ALL.into_iter().map(TaskEvent::name))
        .chain(WorktreeEvent::ALL.into_iter().map(WorktreeEvent::name))
        .chain(ToolEvent::ALL.into_iter().map(ToolEvent::name))
    }

    pub(crate) fn hook_catalog(&self) -> Vec<HookDescription> {
        self.matching_hooks(
            |hooks| &hooks.descriptions,
            |description| !description.completed(),
        )
        .collect()
    }

    pub(crate) fn hook_timings(&self) -> BTreeMap<String, crate::configured_hooks::HookTiming> {
        self.hook_runtime().timings()
    }

    pub(crate) fn disabled_hook_count(&self) -> Option<usize> {
        let settings = self.hook_settings.read().expect("hook settings");
        settings.disabled().then(|| {
            let mut live = self.live_hooks.write().expect("live hooks");
            let settings_hooks = live.commands(&settings).descriptions.len();
            let plugins = self.plugin_hooks.read().expect("plugin hooks");
            let plugin_hooks = plugins
                .iter()
                .map(|plugin| plugin.commands.descriptions.len())
                .sum::<usize>();
            let skill_hooks = self
                .skill_hooks
                .read()
                .expect("skill hooks")
                .iter()
                .flat_map(|entry| &entry.commands.descriptions)
                .filter(|description| !description.completed())
                .count();
            let still_running = if settings.managed_disabled {
                0
            } else {
                settings.managed.descriptions.len()
            };
            settings_hooks + plugin_hooks + skill_hooks - still_running
        })
    }

    pub(super) fn enabled(&self) -> bool {
        self.any_hooks(|hooks| !hooks.hooks.is_empty())
    }

    pub fn has_end_hooks(&self) -> bool {
        self.any_hooks(|hooks| !hooks.end_hooks.is_empty())
    }

    pub fn has_start_hooks(&self, source: StartSource) -> bool {
        self.start_hooks(source).next().is_some()
    }

    pub fn needs_session_start(&self, source: StartSource) -> bool {
        self.has_start_hooks(source)
            || source != StartSource::Compact
                && self.any_hooks(|hooks| !hooks.file_hooks.is_empty())
    }

    pub fn configure_file_watches(
        &self,
        cwd: &Path,
        input: &Value,
        sdk: Option<(&Hooks, &Host)>,
        paths: Option<BTreeSet<PathBuf>>,
    ) {
        let sdk_enabled = !self.hooks_disabled();
        let mut session = self.current.lock().expect("hook session");
        let source = watch::Source {
            session: Arc::downgrade(&self.current),
            generation: session.generation,
            interactive: !session.print,
            cwd: cwd.to_owned(),
            commands: self
                .matching_hooks(|hooks| &hooks.file_hooks, |_| true)
                .collect(),
            environment: self.shell_environment.clone(),
        };
        session
            .watch
            .configure(source, input, sdk, sdk_enabled, paths);
    }

    pub fn shell_directory(&self) -> Option<PathBuf> {
        self.current
            .lock()
            .expect("hook session")
            .shell_directory
            .clone()
    }

    pub fn hooks_disabled(&self) -> bool {
        self.hook_settings.read().expect("hook settings").disabled()
    }

    pub(crate) fn task_hooks(&self, event: TaskEvent) -> impl Iterator<Item = ConfiguredHook> {
        self.matching_hooks(|hooks| &hooks.task_hooks, |(source, _)| *source == event)
            .map(|(_, hook)| hook)
    }

    pub(crate) fn has_tool_hooks(&self) -> bool {
        self.any_hooks(|hooks| {
            !(hooks.tool_hooks.is_empty()
                && hooks.turn_hooks.is_empty()
                && hooks.task_hooks.is_empty())
        })
    }

    pub(crate) fn worktree_hooks(
        &self,
        event: WorktreeEvent,
    ) -> impl Iterator<Item = ConfiguredHook> {
        self.matching_hooks(
            |hooks| &hooks.worktree_hooks,
            |(source, _)| *source == event,
        )
        .map(|(_, hook)| hook)
        .filter(ConfiguredHook::enabled)
    }

    pub(crate) fn has_prompt_hooks(&self) -> bool {
        self.has_turn_hooks(PROMPT)
            || self.has_turn_hooks(PROMPT_EXPANSION)
            || self.mods().handles("prompt.submit")
    }

    pub(crate) fn mods(&self) -> Arc<crate::mods::Mods> {
        self.mods.read().expect("mods").clone()
    }

    pub(crate) fn set_mods(&self, mods: crate::mods::Mods) {
        *self.mods.write().expect("mods") = Arc::new(mods);
    }

    pub(crate) fn managed_hooks_disabled(&self) -> bool {
        self.hook_settings
            .read()
            .expect("hook settings")
            .managed_disabled
    }

    pub(crate) fn skill_shell_disabled(&self) -> bool {
        self.hook_settings
            .read()
            .expect("hook settings")
            .skill_shell_disabled
    }

    pub(crate) fn has_turn_hooks(&self, event: &str) -> bool {
        self.any_hooks(|hooks| {
            hooks
                .turn_hooks
                .iter()
                .any(|(name, _, hook)| *name == event && !hook.completed())
        })
    }

    pub(crate) fn tool_hooks(&self, event: ToolEvent) -> impl Iterator<Item = ConfiguredToolHook> {
        self.matching_hooks(
            |hooks| &hooks.tool_hooks,
            |entry| entry.event == event && !entry.hook.completed(),
        )
    }

    pub(crate) fn turn_hooks(
        &self,
        event: &'static str,
        value: &str,
    ) -> impl Iterator<Item = ConfiguredHook> {
        self.matching_hooks(
            |hooks| &hooks.turn_hooks,
            |(name, matcher, hook)| {
                *name == event
                    && !hook.completed()
                    && if event == STOP_FAILURE {
                        noa_code_tools::hooks::matches_error_event(matcher, value)
                    } else {
                        noa_code_tools::hooks::matches_event(matcher, value)
                    }
            },
        )
        .map(|(_, _, hook)| hook)
    }

    pub(crate) fn model_switch_hooks(
        &self,
        event: &'static str,
        canonical: Option<&str>,
    ) -> impl Iterator<Item = ConfiguredHook> {
        self.matching_hooks(
            |hooks| &hooks.turn_hooks,
            |(name, matcher, hook)| {
                *name == event
                    && hook.enabled()
                    && canonical
                        .is_none_or(|model| noa_code_tools::hooks::matches_event(matcher, model))
            },
        )
        .map(|(_, _, hook)| hook)
    }
}
