use super::{catalog, runtime};
use crate::settings;

fn launch_prompt(name: &str, args: &str) -> String {
    let args = args.trim();
    if args.is_empty() {
        format!(
            "Run the workflow /{name} now: call the Workflow tool with `name` set to \"{name}\" and no `args`."
        )
    } else {
        format!(
            "Run the workflow /{name} now: call the Workflow tool with `name` set to \"{name}\" and pass this request to the script as structured `args`:\n\n{args}"
        )
    }
}

pub(crate) fn command_launch_prompt(
    text: &str,
    is_skill: impl FnOnce(&str) -> bool,
    exists: impl FnOnce(&str) -> bool,
) -> Option<String> {
    let (name, args) = match runtime::Command::parse(text) {
        Some(runtime::Command::Run { name, args }) => (name, args),
        Some(_) => return None,
        None => {
            let (head, rest) = crate::tui::split_command(text);
            let name = head.strip_prefix('/')?;
            if name.is_empty()
                || name != catalog::BUNDLED_DEEP_RESEARCH_NAME && crate::tui::builtin_command(head)
                || is_skill(name)
            {
                return None;
            }
            (name, rest)
        }
    };
    exists(name).then(|| launch_prompt(name, args))
}

pub(super) fn prompt_triggers_workflow(
    prompt: &str,
    keyword_trigger_enabled: bool,
    workflows_disabled: bool,
) -> bool {
    if !keyword_trigger_enabled || workflows_disabled {
        return false;
    }
    contains_keyword_word(prompt, "ultracode")
}

fn contains_keyword_word(text: &str, keyword: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let needle = keyword.as_bytes();
    if needle.is_empty() || bytes.len() < needle.len() {
        return false;
    }
    let mut offset = 0;
    while let Some(pos) = lower[offset..].find(keyword) {
        let start = offset + pos;
        let end = start + needle.len();
        let left_ok = start == 0 || !is_word_byte(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_word_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

pub(crate) fn prompt_workflow_guidance(
    prompt: &str,
    settings: &settings::Settings,
) -> Option<String> {
    if !prompt_triggers_workflow(
        prompt,
        settings.workflow_keyword_trigger_enabled(),
        settings.workflows_disabled(),
    ) {
        return None;
    }
    let (guideline, _) = settings.workflow_size_guideline();
    let max_concurrent = settings.workflow_max_concurrent_agents();
    let stagger = settings.workflow_prefix_stagger();
    let mut parts = vec![format!(
        "Dynamic workflow mode activated (max concurrent agents: {max_concurrent}, prefix stagger: {}ms).",
        stagger.as_millis()
    )];
    if let Some(advice) = guideline.prompt_advice() {
        parts.push(advice.to_owned());
    }
    Some(parts.join(" "))
}
