use noa_code_agent::{Agent, HARNESS_PROMPT};
use noa_code_tools::memory::MemoryDirectory;
use noa_code_tools::{AgentDefinition, PermissionRules};

use crate::settings;

pub(super) fn apply_memory_prompt(
    agent: &Agent,
    rules: &PermissionRules,
    memory: Option<MemoryDirectory>,
) -> Option<MemoryDirectory> {
    let prompt = memory.as_ref().map_or_else(String::new, |directory| {
        settings::memory::prompt(directory, |path| rules.permits_context_file(path))
    });
    agent
        .system_update
        .write()
        .expect("system prompt update")
        .auto_memory = prompt;
    memory
}

pub(super) fn agent_profile_context(
    definition: &AgentDefinition,
    teammate: bool,
    split_pane: bool,
) -> (String, Option<u32>) {
    let body = &definition.prompt;
    let system = if teammate && !split_pane {
        let mut prompt = HARNESS_PROMPT.to_owned();
        crate::append_prompt(&mut prompt, body);
        prompt
    } else if body.trim().is_empty() {
        HARNESS_PROMPT.to_owned()
    } else {
        body.to_owned()
    };
    (
        system,
        definition.auto_compact_window.filter(|_| !split_pane),
    )
}
