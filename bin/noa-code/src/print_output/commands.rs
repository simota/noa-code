use serde_json::{Value, json};

pub(crate) fn sdk_skill_commands(files: &noa_code_tools::ContextFiles) -> Vec<Value> {
    files
        .skills()
        .map(|(name, description)| {
            let description = match files.user_skill_source(&name) {
                Some("plugin") => match name.split_once(':') {
                    Some((plugin, _)) => format!("({plugin}) {description}"),
                    None => description,
                },
                Some("userSettings") => format!("{description} (user)"),
                Some("projectSettings") => format!("{description} (project)"),
                _ => description,
            };
            let hint = files.skill_argument_hint(&name).unwrap_or_default();
            json!({"name":name,"description":description,"argumentHint":hint})
        })
        .collect()
}

pub(crate) fn sdk_commands(
    slash_commands: bool,
    advisor_enabled: bool,
    skills: impl IntoIterator<Item = Value>,
    mcp: &crate::mcp::Connections,
) -> Vec<Value> {
    if !slash_commands {
        return Vec::new();
    }
    crate::tui::sdk_builtin_commands()
        .chain(skills)
        .chain(mcp.sdk_prompt_commands())
        .filter(|entry| advisor_enabled || entry["name"] != "advisor")
        .collect()
}
