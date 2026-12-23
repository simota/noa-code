use std::path::Path;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::configured_hooks::{ConfiguredHook, HookDescription, HookRuntime, register_hook};
use crate::sdk_hooks::{
    CWD_CHANGED, CompactEvent, CompactTrigger, DIRECTORY_ADDED, EndReason, FILE_CHANGED,
    MESSAGE_DISPLAY, POST_BATCH, PROMPT, SESSION_END, SESSION_START, STOP, StartSource,
    TEAMMATE_IDLE, ToolEvent,
};
use crate::task_hooks::Event as TaskEvent;
use crate::worktree::hooks::Event as WorktreeEvent;

use super::hook_settings::{HookPlugin, HookRegistration};
use super::{ConfiguredToolHook, DirectorySettings, DirectorySource};

#[derive(Clone, Default)]
pub(super) struct HookCommands {
    pub(super) runtime: HookRuntime,
    pub(super) descriptions: Vec<HookDescription>,
    pub(super) hooks: Vec<(DirectorySource, ConfiguredHook)>,
    pub(super) start_hooks: Vec<(StartSource, ConfiguredHook)>,
    pub(super) end_hooks: Vec<(EndReason, ConfiguredHook)>,
    pub(super) compact_hooks: Vec<(CompactEvent, CompactTrigger, ConfiguredHook)>,
    pub(super) file_hooks: Vec<(String, ConfiguredHook)>,
    pub(super) cwd_hooks: Vec<ConfiguredHook>,
    pub(super) task_hooks: Vec<(TaskEvent, ConfiguredHook)>,
    pub(super) worktree_hooks: Vec<(WorktreeEvent, ConfiguredHook)>,
    pub(super) tool_hooks: Vec<ConfiguredToolHook>,
    pub(super) turn_hooks: Vec<(&'static str, String, ConfiguredHook)>,
}

pub(super) fn fits_skill_hook_budget<'a>(
    (mut count, mut matcher_chars): (usize, usize),
    descriptions: impl Iterator<Item = &'a HookDescription>,
) -> bool {
    for description in descriptions {
        count += 1;
        matcher_chars += description.matcher.chars().count();
    }
    count <= 1024 && matcher_chars <= 16_384
}

impl HookCommands {
    pub(super) fn register(
        &mut self,
        layer: &Map<String, Value>,
        source_dir: &Path,
        plugin: Option<HookPlugin<'_>>,
        registration: HookRegistration<'_>,
        source: (&str, Option<&Path>),
    ) {
        let Some(hooks) = layer.get("hooks").and_then(Value::as_object) else {
            return;
        };
        let origin = (Arc::from(source.0), source.1.map(Arc::from));
        let label: Arc<str> = match registration {
            HookRegistration::Settings { .. } => "[settings]".into(),
            HookRegistration::Plugin(name) => format!("[plugin:{name}]").into(),
            HookRegistration::Skill => "[skill]".into(),
        };
        for event in DirectorySettings::hook_events() {
            let tool_event = ToolEvent::ALL.into_iter().find(|tool| tool.name() == event);
            let configured = HookDescription::collect(
                hooks,
                event,
                origin.clone(),
                &self.runtime,
                matches!(registration, HookRegistration::Settings { managed: true }),
                tool_event.is_some(),
                matches!(registration, HookRegistration::Skill),
            )
            .collect::<Vec<_>>();
            for mut description in configured {
                if let Some((root, project, options)) = &plugin {
                    description.hook =
                        description
                            .hook
                            .with_plugin_options(root, project, options.clone());
                }
                let matcher = description.matcher.clone();
                let hook = description.hook.clone();
                self.add_hook(event, tool_event, &matcher, source_dir, &hook, &label);
                register_hook(
                    &mut self.descriptions,
                    hook,
                    |entry| {
                        (entry.event == event && entry.matcher == matcher).then_some(&entry.hook)
                    },
                    |_| description,
                );
            }
        }
    }

    fn add_hook(
        &mut self,
        event: &'static str,
        tool_event: Option<ToolEvent>,
        matcher: &str,
        source_dir: &Path,
        hook: &ConfiguredHook,
        label: &Arc<str>,
    ) {
        let matches = |value| noa_code_tools::hooks::matches_event(matcher, value);
        if event == DIRECTORY_ADDED {
            for source in [
                DirectorySource::SlashCommand,
                DirectorySource::RegisterRepoRoot,
            ]
            .into_iter()
            .filter(|source| matches(source.name()))
            {
                register_hook(
                    &mut self.hooks,
                    hook.clone(),
                    |(previous, existing)| (*previous == source).then_some(existing),
                    |hook| (source, hook),
                );
            }
        } else if event == SESSION_END {
            for reason in EndReason::ALL
                .into_iter()
                .filter(|reason| matches(reason.name()))
            {
                register_hook(
                    &mut self.end_hooks,
                    hook.clone(),
                    |(previous, existing)| (*previous == reason).then_some(existing),
                    |hook| (reason, hook),
                );
            }
        } else if event == SESSION_START {
            for source in StartSource::ALL
                .into_iter()
                .filter(|source| matches(source.name()))
            {
                register_hook(
                    &mut self.start_hooks,
                    hook.clone(),
                    |(previous, existing)| (*previous == source).then_some(existing),
                    |hook| (source, hook),
                );
            }
        } else if event == CWD_CHANGED {
            register_hook(
                &mut self.cwd_hooks,
                hook.clone(),
                |hook| Some(hook),
                |hook| hook,
            );
        } else if event == FILE_CHANGED {
            register_hook(
                &mut self.file_hooks,
                hook.clone(),
                |(pattern, existing)| (pattern == matcher).then_some(existing),
                |hook| (matcher.to_owned(), hook),
            );
        } else if let Some(event) = tool_event {
            register_hook(
                &mut self.tool_hooks,
                hook.clone(),
                |previous| {
                    (previous.event == event && previous.matcher == matcher)
                        .then_some(&previous.hook)
                },
                |hook| ConfiguredToolHook {
                    event,
                    matcher: matcher.to_owned(),
                    directory: source_dir.to_owned(),
                    hook,
                    label: label.clone(),
                },
            );
        } else if let Some(event) = TaskEvent::ALL.into_iter().find(|task| task.name() == event) {
            register_hook(
                &mut self.task_hooks,
                hook.clone(),
                |(previous, existing)| (*previous == event).then_some(existing),
                |hook| (event, hook),
            );
        } else if let Some(event) = WorktreeEvent::ALL
            .into_iter()
            .find(|worktree| worktree.name() == event)
        {
            register_hook(
                &mut self.worktree_hooks,
                hook.clone(),
                |(previous, existing)| (*previous == event).then_some(existing),
                |hook| (event, hook),
            );
        } else if let Some(event) = [CompactEvent::Before, CompactEvent::After]
            .into_iter()
            .find(|compact| compact.name() == event)
        {
            for trigger in [CompactTrigger::Manual, CompactTrigger::Auto]
                .into_iter()
                .filter(|trigger| matches(trigger.name()))
            {
                register_hook(
                    &mut self.compact_hooks,
                    hook.clone(),
                    |(previous, value, existing)| {
                        (*previous == event && *value == trigger).then_some(existing)
                    },
                    |hook| (event, trigger, hook),
                );
            }
        } else {
            let matcher = if matches!(
                event,
                PROMPT | MESSAGE_DISPLAY | POST_BATCH | STOP | TEAMMATE_IDLE
            ) {
                ""
            } else {
                matcher
            };
            register_hook(
                &mut self.turn_hooks,
                hook.clone(),
                |(previous, pattern, existing)| {
                    (*previous == event && pattern == matcher).then_some(existing)
                },
                |hook| (event, matcher.to_owned(), hook),
            );
        }
    }
}
