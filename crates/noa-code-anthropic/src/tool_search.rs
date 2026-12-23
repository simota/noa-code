use std::collections::{BTreeMap, BTreeSet};

use noa_code_core::{ToolSearchCatalog, ToolSpec};
use serde_json::{Value, json};

use crate::request_body::{model_tool_name_allowed, sort_tools, tool_json};

pub(crate) fn apply_tool_search(
    body: &mut Value,
    catalog: ToolSearchCatalog<'_>,
    generation: bool,
) -> bool {
    let definitions: BTreeMap<_, _> = catalog
        .definitions
        .iter()
        .filter(|tool| tool.name != catalog.search_name && model_tool_name_allowed(&tool.name))
        .map(|tool| (tool.name.as_str(), tool))
        .collect();
    if definitions.is_empty()
        || !body["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .any(|tool| tool["name"] == catalog.search_name)
    {
        return false;
    }
    let referenced = attach_tool_references(
        body["messages"].as_array_mut().expect("messages array"),
        catalog.search_name,
        &definitions,
    );
    let tools = body["tools"].as_array_mut().expect("tools array");
    let active: BTreeSet<_> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .filter(|name| definitions.contains_key(name))
        .map(str::to_owned)
        .collect();
    if referenced.is_empty() && active.len() == definitions.len() {
        return false;
    }
    tools.retain(|tool| {
        !tool["name"]
            .as_str()
            .is_some_and(|name| definitions.contains_key(name))
    });
    for (name, spec) in definitions {
        let mut tool = tool_json(spec);
        if generation {
            tool["eager_input_streaming"] = json!(true);
        }
        if !active.contains(name) || referenced.contains(name) {
            tool["defer_loading"] = json!(true);
        }
        tools.push(tool);
    }
    sort_tools(tools);
    true
}

fn attach_tool_references(
    messages: &mut [Value],
    search_name: &str,
    definitions: &BTreeMap<&str, &ToolSpec>,
) -> BTreeSet<String> {
    let mut searches = BTreeSet::new();
    let mut referenced = BTreeSet::new();
    for message in messages {
        let assistant = message["role"] == "assistant";
        let blocks = message["content"]
            .as_array_mut()
            .expect("message content array");
        if assistant {
            searches.clear();
            searches.extend(
                blocks
                    .iter()
                    .filter(|block| block["type"] == "tool_use" && block["name"] == search_name)
                    .filter_map(|block| block["id"].as_str())
                    .map(str::to_owned),
            );
            continue;
        }
        for block in blocks {
            if block["type"] != "tool_result"
                || block["is_error"] == true
                || !block["tool_use_id"]
                    .as_str()
                    .is_some_and(|id| searches.remove(id))
            {
                continue;
            }
            let names =
                ToolSearchCatalog::matched_names(block["content"].as_str().unwrap_or_default());
            let refs: Vec<_> = names
                .into_iter()
                .filter(|name| definitions.contains_key(name.as_str()))
                .map(|name| {
                    let reference = json!({"type":"tool_reference", "tool_name":name});
                    referenced.insert(name);
                    reference
                })
                .collect();
            if !refs.is_empty() {
                block["content"] = Value::Array(refs);
            }
        }
    }
    referenced
}
