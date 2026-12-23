pub(crate) mod catalog;
mod preferences;
mod prompts;
mod runner;
pub(crate) mod runtime;
pub(crate) mod schema;
#[cfg(test)]
mod tests;

pub(crate) use preferences::{
    SizeGuideline, parse_max_concurrent_agents, parse_prefix_stagger_ms, save_keyword_trigger,
    save_size_guideline,
};
pub(crate) use prompts::{command_launch_prompt, prompt_workflow_guidance};
pub(crate) use runner::{PrefixKey, StaggerRole, WorkflowRunner};

pub(crate) const MAX_CONCURRENT_AGENTS_ENV: &str = "CLAUDE_CODE_WORKFLOW_MAX_CONCURRENT_AGENTS";
pub(crate) const PREFIX_STAGGER_MS_ENV: &str = "CLAUDE_CODE_WORKFLOW_PREFIX_STAGGER_MS";
pub(crate) const KEYWORD_TRIGGER_ENABLED: &str = "workflowKeywordTriggerEnabled";
pub(crate) const SIZE_GUIDELINE: &str = "workflowSizeGuideline";
const DEFAULT_PREFIX_STAGGER_MS: u64 = 5_000;
