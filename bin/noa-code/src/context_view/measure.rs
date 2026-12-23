use std::sync::Arc;

use noa_code_core::{Message, ToolSpec};
use serde_json::json;

use super::{Snapshot, estimate, mcp_server};

impl Snapshot {
    pub(super) fn measure(
        system: &str,
        tools: impl Iterator<Item = ToolSpec>,
        history: Arc<Vec<Message>>,
    ) -> Self {
        let mut snapshot = Self {
            system: system.into(),
            tools: tools.collect(),
            history,
            ..Self::default()
        };
        let mut file = None;
        let mut imported = None;
        let mut imports = Vec::new();
        let mut imported_bytes = 0;
        let mut prompt = String::new();
        let mut offset = 0;
        for line in system.split_inclusive('\n') {
            let text = line.trim_end_matches('\n');
            if let Some((path, scope, end, start)) = file {
                if let Some((path, start)) = imported {
                    if text == "</imported_instructions>" {
                        imported_bytes += offset - start + line.len();
                        let tokens = estimate(offset - start);
                        imports.push((json!({"path":path,"type":scope,"tokens":tokens}), tokens));
                        imported = None;
                    }
                } else if text == end {
                    let tokens = estimate(offset - start - imported_bytes);
                    snapshot.memory_tokens += tokens;
                    snapshot
                        .memory_files
                        .push(json!({"path":path,"type":scope,"tokens":tokens}));
                    for (entry, tokens) in imports.drain(..) {
                        snapshot.memory_files.push(entry);
                        snapshot.memory_tokens += tokens;
                    }
                    imported_bytes = 0;
                    file = None;
                } else if let Some(path) = text
                    .strip_prefix("<imported_instructions file=\"")
                    .and_then(|text| text.strip_suffix("\">"))
                {
                    imported = Some((path, offset));
                }
            } else if let Some(path) = text
                .strip_prefix("<user_instructions file=\"")
                .and_then(|text| text.strip_suffix("\">"))
            {
                file = Some((path, "User", "</user_instructions>", offset));
            } else if let Some(path) = text
                .strip_prefix("<project_instructions file=\"")
                .and_then(|text| text.strip_suffix("\">"))
            {
                file = Some((path, "Project", "</project_instructions>", offset));
            } else {
                prompt.push_str(line);
            }
            offset += line.len();
        }
        if let Some((_, _, _, start)) = file {
            prompt.push_str(&system[start..]);
        }
        snapshot.prompt_tokens = estimate(prompt.len());
        if !snapshot.memory_files.is_empty() {
            snapshot.system_without_memory = Some(prompt.into());
        }
        for tool in &*snapshot.tools {
            let count = estimate(
                tool.name.len() + tool.description.len() + tool.input_schema.to_string().len(),
            );
            if let Some(server) = mcp_server(&tool.name) {
                snapshot.mcp_tokens += count;
                snapshot.mcp_tools.push(
                    json!({"name":tool.name,"serverName":server,"tokens":count,"isLoaded":true}),
                );
            } else {
                snapshot.builtin_tokens += count;
            }
        }
        for message in &*snapshot.history {
            snapshot.messages.push(message);
        }
        snapshot
    }
}
