use std::borrow::Cow;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_agent::{MessageLog, SystemPromptOverride, SystemPromptUpdate};

use crate::settings::instructions::InstructionSettings;

use super::{DirectorySettings, PreparedConversationPrompt};

impl DirectorySettings {
    pub(crate) fn instructions(&self) -> Option<&InstructionSettings> {
        self.instructions.as_ref()
    }

    pub(crate) fn instruction_snapshot_matches(&self, primary: &str, additional: &str) -> bool {
        let system = self.system_update.read().expect("system prompt update");
        let current = system.primary.as_deref().or_else(|| {
            let (base, range) = system.prompt_override.as_ref().map_or_else(
                || {
                    self.prompt_options
                        .as_ref()
                        .map(|(_, base)| (base.as_ref(), &system.range))
                },
                |replacement| Some((replacement.base.as_str(), &replacement.range)),
            )?;
            base.get(range.clone())
        });
        current == Some(primary) && system.additional == additional
    }

    pub fn configure_instructions(
        &mut self,
        loader: InstructionSettings,
        range: Range<usize>,
        roots: &[PathBuf],
    ) -> Result<(), String> {
        self.instructions = Some(loader);
        self.system_update
            .write()
            .expect("system prompt update")
            .range = range;
        self.refresh_auto_memory();
        self.refresh_additional_instructions(roots)
    }

    pub(crate) fn refresh_auto_memory(&self) {
        if let Some(loader) = &self.instructions {
            let memory = loader.auto_memory_prompt();
            self.system_update
                .write()
                .expect("system prompt update")
                .auto_memory = memory;
        }
    }

    pub(crate) fn set_profile_memory(
        &self,
        directory: Option<noa_code_tools::memory::MemoryDirectory>,
    ) {
        if let Some(loader) = &self.instructions {
            loader.set_profile_memory(directory);
            self.refresh_auto_memory();
        }
    }

    pub fn effective_system<'a>(&self, base: &'a str) -> Cow<'a, str> {
        self.system_update
            .read()
            .expect("system prompt update")
            .apply(base)
    }

    pub fn refresh_additional_instructions(&self, roots: &[PathBuf]) -> Result<(), String> {
        if let Some(loader) = &self.instructions {
            let additional = loader.additional(roots)?;
            self.system_update
                .write()
                .expect("system prompt update")
                .additional = additional;
        }
        Ok(())
    }

    pub(crate) fn remove_workspace_directory(
        &self,
        context: &noa_code_tools::ContextFiles,
        path: &Path,
    ) -> Result<(), String> {
        context.remove_workspace_directory(path);
        let result =
            self.refresh_additional_instructions(&context.explicit_workspace_directories());
        if result.is_err() {
            self.system_update
                .write()
                .expect("system prompt update")
                .additional
                .clear();
        }
        result
    }

    pub(crate) fn configure_prompt(&mut self, options: Arc<crate::PromptOptions>, base: &str) {
        self.prompt_options = Some((options, Arc::from(base)));
    }

    pub(crate) fn configure_dynamic_sections(&self, base: &str, saved_dynamic_context: bool) {
        let exclude = self.prompt_options.as_ref().is_some_and(|(options, _)| {
            options.relocates_dynamic_sections(base, saved_dynamic_context)
        });
        self.system_update
            .write()
            .expect("system prompt update")
            .exclude_dynamic_sections = exclude;
    }

    pub(crate) fn has_compaction_prompt(&self) -> bool {
        self.prompt_options.is_some()
    }

    pub(crate) fn rebuilds_system_prompt(&self) -> bool {
        self.prompt_options
            .as_ref()
            .is_some_and(|(options, _)| !options.snapshot)
    }

    pub(crate) fn prepare_request_prompt(
        &self,
        journal: Option<&mut dyn MessageLog>,
    ) -> Result<(), String> {
        let Some((options, original)) = &self.prompt_options else {
            return Ok(());
        };
        let journal = journal.filter(|journal| journal.system_prompt_unrecorded());
        if options.snapshot && journal.is_none() {
            return Ok(());
        }
        let mut system = self.system_update.write().expect("system prompt update");
        let primary = system
            .primary
            .as_deref()
            .unwrap_or(&original[system.range.clone()]);
        if !options.snapshot {
            let (base, range) = options.build(primary)?;
            system.prompt_override = Some(SystemPromptOverride { base, range });
        } else if let Some(journal) = journal {
            let (base, range) = system
                .prompt_override
                .as_ref()
                .map_or((original.as_ref(), &system.range), |saved| {
                    (saved.base.as_str(), &saved.range)
                });
            let prefix = system
                .main_agent_prefix
                .as_deref()
                .unwrap_or(&base[..range.start]);
            let snapshot = format!("{prefix}{primary}{}", &base[range.end..]);
            journal
                .record_instruction_refresh(&snapshot, prefix.len()..prefix.len() + primary.len())
                .map_err(|error| format!("cannot save initial system prompt: {error}"))?;
        }
        Ok(())
    }

    pub(crate) fn prepare_conversation_prompt(
        &self,
        roots: &[PathBuf],
    ) -> Result<Option<PreparedConversationPrompt>, String> {
        let Some((loader, (options, _))) =
            self.instructions.as_ref().zip(self.prompt_options.as_ref())
        else {
            return Ok(None);
        };
        let (primary, additional) = loader.load_conversation_instructions(roots)?;
        let (base, range) = options.build(&primary.text)?;
        Ok(Some(PreparedConversationPrompt {
            base: SystemPromptOverride { base, range },
            primary,
            additional,
            snapshot: options.snapshot,
        }))
    }

    pub(crate) fn restore_conversation_prompt(&self, base: &str, range: Option<Range<usize>>) {
        if !self
            .prompt_options
            .as_ref()
            .is_some_and(|(options, _)| options.snapshot)
        {
            return;
        }
        let range = range.unwrap_or_else(|| SystemPromptUpdate::saved_instruction_range(base));
        let mut system = self.system_update.write().expect("system prompt update");
        system.primary = Some(base[range.clone()].to_owned());
        system.prompt_override = Some(SystemPromptOverride {
            base: base.to_owned(),
            range,
        });
    }

    pub(crate) fn apply_conversation_prompt(
        &self,
        prompt: PreparedConversationPrompt,
        compacted: bool,
    ) {
        let PreparedConversationPrompt {
            base,
            primary,
            additional,
            ..
        } = prompt;
        {
            let mut system = self.system_update.write().expect("system prompt update");
            system.prompt_override = Some(base);
            system.primary = Some(primary.text);
            system.additional = additional.text;
        }
        self.refresh_auto_memory();
        self.instructions
            .as_ref()
            .expect("configured conversation instructions")
            .observe_instructions(
                primary.events.into_iter().chain(additional.events),
                compacted,
            );
    }

    pub fn reload_compacted_instructions(
        &self,
        roots: &[PathBuf],
        journal: Option<&mut dyn MessageLog>,
    ) -> Result<(), String> {
        let Some(prompt) = self.prepare_conversation_prompt(roots)? else {
            return Ok(());
        };
        if let Some(journal) = journal.filter(|_| prompt.snapshot) {
            journal
                .record_instruction_refresh(&prompt.base.base, prompt.base.range.clone())
                .map_err(|error| format!("cannot save instruction snapshot: {error}"))?;
        }
        self.apply_conversation_prompt(prompt, true);
        Ok(())
    }

    pub fn prepare_instruction_reload(
        &self,
        roots: &[PathBuf],
    ) -> Result<Option<SystemPromptUpdate>, String> {
        self.instructions
            .as_ref()
            .map(|loader| {
                let current = self.system_update.read().expect("system prompt update");
                Ok(SystemPromptUpdate {
                    range: current.range.clone(),
                    prompt_override: current.prompt_override.clone(),
                    main_agent_prefix: current.main_agent_prefix.clone(),
                    pending_main_agent_prefix: current.pending_main_agent_prefix.clone(),
                    defer_main_agent_prefix: current.defer_main_agent_prefix,
                    primary: Some(loader.primary()?),
                    additional: loader.additional(roots)?,
                    auto_memory: loader.auto_memory_prompt(),
                    exclude_dynamic_sections: current.exclude_dynamic_sections,
                    policy: current.policy.clone(),
                    output_style: current.output_style.clone(),
                    request_appendix: current.request_appendix.clone(),
                    response_language: current.response_language.clone(),
                    abbreviate_tool_descriptions: current.abbreviate_tool_descriptions,
                })
            })
            .transpose()
    }
}
