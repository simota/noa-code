use std::cmp::Reverse;
use std::collections::BTreeSet;

use noa_code_core::{ToolOutput, ToolSpec};
use serde_json::{Value, json};

pub(super) enum Query<'a> {
    Names(Vec<&'a str>),
    Keywords {
        required: Vec<String>,
        optional: Vec<String>,
    },
}

impl<'a> Query<'a> {
    pub(super) fn parse(value: &'a str) -> Result<Self, &'static str> {
        let value = value.trim();
        if value
            .get(.."select:".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("select:"))
        {
            let names = &value["select:".len()..];
            let names: Vec<_> = names
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .collect();
            if names.is_empty() {
                return Err("select: requires at least one tool name");
            }
            return Ok(Self::Names(names));
        }
        let mut required = Vec::new();
        let mut optional = Vec::new();
        for term in value.split_whitespace() {
            if let Some(required_term) = term.strip_prefix('+') {
                if required_term.is_empty() {
                    return Err("+ must precede a name filter");
                }
                required.push(required_term.to_ascii_lowercase());
            } else {
                optional.push(term.to_ascii_lowercase());
            }
        }
        if required.is_empty() && optional.is_empty() {
            return Err("query must contain a tool name or keywords");
        }
        Ok(Self::Keywords { required, optional })
    }

    pub(super) fn select(&self, tools: Vec<ToolSpec>, limit: usize) -> Vec<String> {
        match self {
            Self::Names(names) => {
                let available: BTreeSet<_> = tools.into_iter().map(|spec| spec.name).collect();
                let mut used = BTreeSet::new();
                names
                    .iter()
                    .copied()
                    .filter(|name| available.contains(*name) && used.insert(*name))
                    .take(limit)
                    .map(str::to_owned)
                    .collect()
            }
            Self::Keywords { required, optional } => {
                let mut ranked: Vec<_> = tools
                    .into_iter()
                    .filter_map(|spec| {
                        let name = spec.name.to_ascii_lowercase();
                        if !required.iter().all(|term| name.contains(term)) {
                            return None;
                        }
                        let description = spec.description.to_ascii_lowercase();
                        let schema = spec.input_schema.to_string().to_ascii_lowercase();
                        let score: usize = optional
                            .iter()
                            .map(|term| {
                                if name.contains(term) {
                                    8
                                } else if description.contains(term) {
                                    3
                                } else if schema.contains(term) {
                                    1
                                } else {
                                    0
                                }
                            })
                            .sum();
                        (score > 0 || !required.is_empty()).then_some((Reverse(score), spec.name))
                    })
                    .collect();
                ranked.sort_unstable();
                ranked
                    .into_iter()
                    .take(limit)
                    .map(|(_, name)| name)
                    .collect()
            }
        }
    }
}

pub(in crate::mcp) fn search_workspace(
    input: &Value,
    inventory: Vec<ToolSpec>,
    deferred: impl Fn(&str) -> bool,
) -> ToolOutput {
    let Some(query_text) = input["query"].as_str() else {
        return ToolOutput::rejected("query must be a string");
    };
    let limit = match input.get("max_results") {
        Some(value) => match value.as_f64() {
            Some(number) => number.trunc(),
            None => return ToolOutput::rejected("max_results must be a number"),
        },
        None => 5.0,
    };
    let deferred_count = inventory.iter().filter(|tool| deferred(&tool.name)).count();
    let matches = match Query::parse(query_text) {
        Ok(Query::Names(mut names)) => {
            for name in &mut names {
                match *name {
                    "KillShell" | "KillBash" => *name = "TaskStop",
                    "Task" => *name = "Agent",
                    "ListPeers" => *name = "ListAgents",
                    _ => {}
                }
            }
            Query::Names(names).select(inventory, usize::MAX)
        }
        Ok(query @ Query::Keywords { .. }) => {
            let mut matches = query.select(
                inventory
                    .into_iter()
                    .filter(|tool| deferred(&tool.name))
                    .collect(),
                usize::MAX,
            );
            let len = if limit.is_sign_negative() {
                matches.len().saturating_sub((-limit) as usize)
            } else {
                limit as usize
            };
            matches.truncate(len);
            matches
        }
        Err(_) => Vec::new(),
    };
    let result = json!({
        "query":query_text,
        "matches":matches,
        "total_deferred_tools":deferred_count,
    });
    ToolOutput::ok(result.to_string()).with_response(result)
}
