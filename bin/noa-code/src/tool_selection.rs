use std::collections::BTreeSet;
use std::sync::Arc;

use clap::Args;
use noa_code_agent::SharedTool;
use noa_code_core::Tool;
use noa_code_tools::PermissionRules;

pub(crate) fn with_live_permissions(
    tool: Box<dyn Tool>,
    rules: &Arc<PermissionRules>,
) -> Box<dyn Tool> {
    let name = tool.spec().name;
    let rules = rules.clone();
    Box::new(SharedTool::from(tool).available_when(move || rules.permits_tool(&name)))
}

pub(crate) fn with_skill_availability(tool: Box<dyn Tool>) -> Box<dyn Tool> {
    let name = tool.spec().name;
    Box::new(
        SharedTool::from(tool).available_when(move || noa_code_tools::skill_permits_tool(&name)),
    )
}

#[derive(Args)]
pub struct Options {
    /// Limit the tools available to the model. Use "" for none or "default" for the usual set.
    #[arg(long, num_args = 1..)]
    tools: Vec<String>,
    /// Remove named tools from the selected set.
    #[arg(long = "disallowedTools", visible_alias = "disallowed-tools", num_args = 1..)]
    denied: Vec<String>,
}

#[derive(Clone)]
pub struct Selection {
    allowed: Option<BTreeSet<String>>,
    denied: BTreeSet<String>,
    denied_rules: Vec<String>,
    bare: bool,
    restricted_tools: BTreeSet<&'static str>,
}

impl Selection {
    pub fn defaults() -> Self {
        Self {
            allowed: None,
            denied: BTreeSet::new(),
            denied_rules: Vec::new(),
            bare: false,
            restricted_tools: BTreeSet::new(),
        }
    }

    pub fn parse(options: Options) -> Result<Self, String> {
        let allowed = parse_names(&options.tools, "--tools")?;
        let use_default =
            options.tools.is_empty() || allowed.len() == 1 && allowed.contains("default");
        let mut denied_rules = Vec::new();
        let mut denied = Vec::new();
        for rule in options.denied.iter().flat_map(|option| tool_names(option)) {
            if let Some((name, pattern)) = rule.split_once('(')
                && pattern.ends_with(')')
                && let Some(tool) = ["Bash", "Skill", "WebFetch"]
                    .into_iter()
                    .find(|tool| tool.eq_ignore_ascii_case(name))
            {
                denied_rules.push(format!("{tool}({pattern}"));
            } else {
                denied.push(rule.to_owned());
            }
        }
        let denied = parse_names(&denied, "--disallowedTools")?;
        Ok(Self {
            allowed: (!use_default).then_some(allowed),
            denied,
            denied_rules,
            bare: false,
            restricted_tools: BTreeSet::new(),
        })
    }

    pub fn with_launch_mode(mut self, mode: crate::settings::LaunchMode) -> Self {
        self.bare = mode.bare;
        if mode.restricted {
            self.restricted_tools = [
                "bash",
                "Monitor",
                "WebFetch",
                "CronCreate",
                "verify",
                "REPL",
            ]
            .into_iter()
            .filter(|name| !self.requests(name))
            .collect();
        }
        self
    }

    pub fn permits(&self, name: &str) -> bool {
        (!self.bare
            || matches!(
                name,
                "bash"
                    | "read"
                    | "edit"
                    | noa_code_tools::mcp::LIST_RESOURCES
                    | noa_code_tools::mcp::READ_RESOURCE
                    | crate::mcp::search::NAME
                    | crate::mcp::search::WAIT_NAME
            )
            || name.starts_with("mcp__"))
            && self.allowed.as_ref().is_none_or(|names| {
                matches_tool(names, name)
                    || name == "Agent" && names.iter().any(|name| name.starts_with("Agent("))
                    || name == "explore" && names.contains("Agent(Explore)")
            })
            && !self.restricted_tools.contains(name)
            && !self.denies(name)
    }

    pub fn denies(&self, name: &str) -> bool {
        matches_tool(&self.denied, name)
            || name == "project_context" && self.denied.contains("Skill")
            || name == "Skill" && self.denied.contains("project_context")
            || name == "explore" && self.denied.contains("Agent(Explore)")
            || self.denied.contains("*")
    }

    pub fn denied_rules(&self) -> &[String] {
        &self.denied_rules
    }

    pub fn requests(&self, name: &str) -> bool {
        self.allowed
            .as_ref()
            .is_some_and(|names| names.contains(name))
    }

    pub fn permits_agent(&self, name: &str) -> bool {
        let parameterized = format!("Agent({name})");
        self.permits("Agent")
            && self
                .allowed
                .as_ref()
                .is_none_or(|names| matches_tool(names, &parameterized))
            && !matches_tool(&self.denied, &parameterized)
    }

    pub fn restrict(&mut self, agent: &noa_code_agent::SessionAgent) -> Result<(), String> {
        if let Some(names) = &agent.tools {
            let names = parse_names(names, "agent tools")?;
            self.allowed = Some(match self.allowed.take() {
                Some(existing) => names
                    .iter()
                    .filter(|name| matches_tool(&existing, name))
                    .chain(existing.iter().filter(|name| matches_tool(&names, name)))
                    .cloned()
                    .collect(),
                None => names,
            });
        }
        let denied = agent
            .disallowed_tools
            .iter()
            .flat_map(|value| tool_names(value))
            .map(|name| name.split_once('(').map_or(name, |(tool, _)| tool))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        self.denied
            .extend(parse_names(&denied, "agent disallowedTools")?);
        Ok(())
    }

    pub fn filter(&self, tools: &mut Vec<Box<dyn Tool>>) {
        tools.retain(|tool| self.permits(&tool.spec().name));
    }

    pub fn requires_verification(&self) -> bool {
        [
            "bash",
            "Monitor",
            "edit",
            "write",
            "NotebookEdit",
            "explore",
            "Agent",
            "Workflow",
            "REPL",
            "verify",
        ]
        .into_iter()
        .any(|name| self.permits(name))
    }

    pub fn arguments(&self) -> Vec<String> {
        let joined = |names: &BTreeSet<String>| {
            names
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(",")
        };
        let mut args = Vec::new();
        if let Some(names) = &self.allowed {
            args.push(format!("--tools={}", joined(names)));
        }
        if !self.denied.is_empty() || !self.denied_rules.is_empty() {
            let names = self
                .denied
                .iter()
                .chain(self.denied_rules.iter())
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(",");
            args.push(format!("--disallowedTools={names}"));
        }
        args
    }
}

fn matches_tool(names: &BTreeSet<String>, name: &str) -> bool {
    let name = if name == noa_code_tools::AskUserQuestion::NAME {
        "ask_user"
    } else {
        name
    };
    names.contains(name)
        || name.starts_with("Agent(") && names.contains("Agent")
        || name.starts_with("mcp__")
            && names.iter().any(|pattern| {
                let Some(server) = pattern.strip_prefix("mcp__") else {
                    return false;
                };
                pattern
                    .strip_suffix('*')
                    .is_some_and(|prefix| name.starts_with(prefix))
                    || !server.contains("__")
                        && name
                            .strip_prefix(pattern)
                            .is_some_and(|rest| rest.starts_with("__"))
            })
}

fn parse_names(options: &[String], flag: &str) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    for name in options
        .iter()
        .flat_map(|option| tool_names(option))
        .filter(|name| !name.is_empty())
    {
        let canonical = if let Some((tool, parameter)) = name.split_once('(')
            && matches!(tool.to_ascii_lowercase().as_str(), "agent" | "task")
            && let Some(kinds) = parameter.strip_suffix(')')
            && !kinds.contains(['(', ')'])
            && kinds
                .split(',')
                .map(str::trim)
                .all(|name| name.split(':').all(noa_code_tools::valid_agent_name))
        {
            let kinds = kinds.split(',').map(str::trim);
            if !kinds.clone().any(|kind| kind == "*") {
                names.extend(kinds.map(|kind| format!("Agent({kind})")));
                continue;
            }
            "agent".to_owned()
        } else {
            if name.contains(['(', ')']) {
                return Err(format!("{flag} expects tool names without input rules"));
            }
            name.to_ascii_lowercase()
        };
        let name = match canonical.as_str() {
            "agent" | "task" => {
                names.insert("Agent".into());
                "explore"
            }
            "askuserquestion" => "ask_user",
            "skill" => "Skill",
            "enterplanmode" => "EnterPlanMode",
            "exitplanmode" => "ExitPlanMode",
            "sendmessage" => "SendMessage",
            "sendusermessage" | "brief" => crate::brief::NAME,
            "taskstop" => "TaskStop",
            "monitor" => "Monitor",
            "websearch" => "WebSearch",
            "webfetch" => "WebFetch",
            "croncreate" => "CronCreate",
            "crondelete" => "CronDelete",
            "cronlist" => "CronList",
            "schedulewakeup" => "ScheduleWakeup",
            "lsp" => crate::lsp::NAME,
            "notebookedit" => "NotebookEdit",
            "endconversation" => noa_code_agent::EndConversation::NAME,
            "toolsearch" => crate::mcp::search::NAME,
            "waitformcpservers" => crate::mcp::search::WAIT_NAME,
            "taskcreate" => "TaskCreate",
            "taskupdate" => "TaskUpdate",
            "taskget" => "TaskGet",
            "tasklist" => "TaskList",
            "todowrite" => "TodoWrite",
            "listmcpresourcestool" => noa_code_tools::mcp::LIST_RESOURCES,
            "readmcpresourcetool" => noa_code_tools::mcp::READ_RESOURCE,
            "workflow" => crate::workflows::runtime::WORKFLOW_TOOL_NAME,
            "repl" => crate::code_mode::REPL_TOOL_NAME,
            _ if name.starts_with("mcp__") => name,
            name => name,
        };
        names.insert(name.to_owned());
    }
    Ok(names)
}

fn tool_names(value: &str) -> impl Iterator<Item = &str> {
    let mut depth: usize = 0;
    value.split(move |ch: char| match ch {
        '(' => {
            depth += 1;
            false
        }
        ')' => {
            depth = depth.saturating_sub(1);
            false
        }
        ',' => depth == 0,
        ch => depth == 0 && ch.is_whitespace(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        options: Options,
    }

    fn selection(flags: &[&str]) -> Selection {
        Selection::parse(
            Cli::try_parse_from(["fixture"].into_iter().chain(flags.iter().copied()))
                .unwrap()
                .options,
        )
        .unwrap()
    }

    #[test]
    fn parses_tool_aliases_and_removes_tools_named_in_both_lists() {
        let selected = selection(&[
            "--tools",
            "Read,Grep",
            "Agent",
            "--disallowed-tools",
            "Read",
        ]);
        assert!(!selected.permits("read"));
        assert!(selected.permits("grep"));
        assert!(selected.permits("explore"));
        assert!(selected.permits("Agent"));
        assert!(!selected.permits("bash"));
        let args = selected.arguments();
        let restored = selection(&args.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(restored.arguments(), args);
    }

    #[test]
    fn distinguishes_defaults_from_the_explicit_empty_toolset() {
        assert!(selection(&[]).permits("bash"));
        assert!(selection(&["--tools", "default"]).permits("bash"));
        assert!(!selection(&["--tools", "default,Read"]).permits("bash"));
        assert!(!selection(&["--tools", ""]).permits("read"));
        assert_eq!(selection(&["--tools", ""]).arguments(), ["--tools="]);
        assert!(!selection(&["--disallowedTools", "*"]).requires_verification());
    }

    #[test]
    fn rejects_scoped_rules_instead_of_interpreting_them_as_tool_names() {
        let cli =
            Cli::try_parse_from(["fixture", "--disallowedTools", "Read(./example.txt)"]).unwrap();
        let error = Selection::parse(cli.options).err().unwrap();
        assert_eq!(
            error,
            "--disallowedTools expects tool names without input rules"
        );
    }

    #[test]
    fn selecting_skill_keeps_scoped_denials_without_enabling_legacy_context() {
        let selected = selection(&["--tools=Skill", "--disallowedTools=Skill(deploy *)"]);
        assert!(selected.permits("Skill"));
        assert!(!selected.permits("project_context"));
        assert_eq!(selected.denied_rules(), ["Skill(deploy *)"]);
        let args = selected.arguments();
        assert_eq!(
            selection(&args.iter().map(String::as_str).collect::<Vec<_>>()).arguments(),
            args
        );
        assert!(selection(&["--disallowedTools=Skill"]).denies("project_context"));
    }

    #[test]
    fn scoped_bash_denial_preserves_the_tool_and_rule_with_nested_parentheses() {
        let selected = selection(&[
            "--tools=Bash,Monitor,Read",
            "--disallowed-tools=bash(printf '%s' $(pwd) *),Read",
        ]);
        assert!(selected.permits("bash"));
        assert!(selected.permits("Monitor"));
        assert!(!selected.permits("read"));
        assert_eq!(selected.denied_rules(), ["Bash(printf '%s' $(pwd) *)"]);
        let args = selected.arguments();
        assert_eq!(
            selection(&args.iter().map(String::as_str).collect::<Vec<_>>()).arguments(),
            args
        );
    }

    #[test]
    fn web_selection_recognizes_canonical_tools_and_domain_denials() {
        let selected = selection(&[
            "--tools=websearch,WebFetch",
            "--disallowedTools=WebSearch,webfetch(domain:*.example.com)",
        ]);
        assert!(!selected.permits("WebSearch"));
        assert!(selected.permits("WebFetch"));
        assert_eq!(selected.denied_rules(), ["WebFetch(domain:*.example.com)"]);
    }

    #[test]
    fn agent_type_rules_narrow_the_tool_without_granting_other_types() {
        let selected = selection(&[
            "--tools=Task(reviewer),Agent(Explore),Read",
            "--disallowedTools=Agent(Explore)",
        ]);
        assert!(selected.permits("Agent"));
        assert!(selected.permits_agent("reviewer"));
        assert!(!selected.permits_agent("general-purpose"));
        assert!(!selected.permits_agent("Explore"));
        assert!(!selected.permits("explore"));
        let args = selected.arguments();
        assert_eq!(
            selection(&args.iter().map(String::as_str).collect::<Vec<_>>()).arguments(),
            args
        );
    }

    #[test]
    fn agent_type_lists_keep_commas_and_spaces_inside_the_selector() {
        let selected = selection(&[
            "--tools=Task(reviewer, researcher), Read",
            "--disallowedTools=Agent(researcher, Explore)",
        ]);
        assert!(selected.permits("read"));
        assert!(selected.permits_agent("reviewer"));
        assert!(!selected.permits_agent("researcher"));
        assert!(!selected.permits_agent("general-purpose"));
        assert!(!selected.permits("explore"));
    }
}
