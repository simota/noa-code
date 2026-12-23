use noa_code_core::PromptCache;
use noa_code_core::instruction_markdown::split_system_prompt;
use serde_json::{Value, json};

pub(super) fn legacy_instructions(system: &str) -> Value {
    let Some((fixed, dynamic)) = split_system_prompt(system) else {
        return json!(system);
    };
    json!(
        [fixed, dynamic.as_str()]
            .into_iter()
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    )
}

pub(super) fn system_message(system: &str, policy: PromptCache) -> Option<Value> {
    let mut content = Vec::new();
    if let Some((fixed, dynamic)) = split_system_prompt(system) {
        push_block(&mut content, fixed, true);
        push_block(&mut content, &dynamic, policy == PromptCache::Conversation);
    } else {
        push_block(&mut content, system, true);
    }
    (!content.is_empty()).then(|| json!({"role":"developer","content":content}))
}

fn push_block(content: &mut Vec<Value>, text: &str, cache: bool) {
    if text.trim().is_empty() {
        return;
    }
    let mut block = json!({"type":"input_text","text":text});
    if cache {
        block["prompt_cache_breakpoint"] = json!({"mode":"explicit"});
    }
    content.push(block);
}

#[cfg(test)]
mod tests {
    use noa_code_core::instruction_markdown::SYSTEM_PROMPT_DYNAMIC_BOUNDARY;

    use super::*;

    #[test]
    fn changing_session_context_keeps_the_same_fixed_breakpoint() {
        let make = |dynamic| {
            system_message(
                &format!("Fixed instructions\n{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}\n{dynamic}"),
                PromptCache::Conversation,
            )
            .unwrap()
        };
        let first = make("Workspace A");
        let second = make("Workspace B");
        assert_eq!(first["content"][0], second["content"][0]);
        assert_ne!(first["content"][1], second["content"][1]);
        assert_eq!(
            first["content"],
            json!([
                {"type":"input_text","text":"Fixed instructions","prompt_cache_breakpoint":{"mode":"explicit"}},
                {"type":"input_text","text":"Workspace A","prompt_cache_breakpoint":{"mode":"explicit"}},
            ])
        );
    }

    #[test]
    fn static_prefix_leaves_changing_instructions_uncached() {
        let message = system_message(
            &format!("Fixed instructions\n{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}\nChanging context"),
            PromptCache::StaticPrefix,
        )
        .unwrap();
        assert_eq!(
            message["content"],
            json!([
                {"type":"input_text","text":"Fixed instructions","prompt_cache_breakpoint":{"mode":"explicit"}},
                {"type":"input_text","text":"Changing context"},
            ])
        );
    }

    #[test]
    fn dynamic_only_instructions_do_not_become_a_static_prefix() {
        let message = system_message(
            &format!("{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}\nChanging context"),
            PromptCache::StaticPrefix,
        )
        .unwrap();
        assert_eq!(
            message["content"],
            json!([{"type":"input_text","text":"Changing context"}])
        );
    }

    #[test]
    fn empty_system_sections_do_not_emit_empty_developer_messages() {
        for policy in [PromptCache::Conversation, PromptCache::StaticPrefix] {
            for system in ["", "\r\n ", SYSTEM_PROMPT_DYNAMIC_BOUNDARY] {
                assert!(system_message(system, policy).is_none());
            }
        }
    }
}
