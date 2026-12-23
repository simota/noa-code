use noa_code_tools::LocalPlugin;
use serde_json::Value;

use super::git;

pub(crate) fn official_skill_marketplace(name: &str, source: &Value) -> bool {
    matches!(
        name,
        "claude-plugins-official"
            | "claude-code-marketplace"
            | "claude-code-plugins"
            | "anthropic-marketplace"
            | "anthropic-plugins"
            | "agent-skills"
            | "anthropic-agent-skills"
            | "life-sciences"
            | "knowledge-work-plugins"
            | "claude-for-legal"
            | "claude-for-financial-services"
            | "financial-services-plugins"
            | "first-party-plugins"
            | "claude-tag-plugins"
    ) && source.get("ref").is_none()
        && source.get("path").is_none()
        && git::github_source(source).is_some_and(|repo| repo.starts_with("anthropics/"))
}

pub(crate) fn is_official_anthropic_marketplace(name: &str, source: &Value) -> bool {
    name == "claude-plugins-official"
        && official_skill_marketplace(name, source)
        && git::github_source(source).as_deref() == Some("anthropics/claude-plugins-official")
}

pub(crate) fn official_channel_marketplace(plugin: &LocalPlugin) -> bool {
    plugin
        .marketplace_source()
        .is_some_and(|(name, source)| is_official_anthropic_marketplace(name, source))
}
