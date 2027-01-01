use super::super::Arguments;
use super::super::cases::{Case, GraderKind};

pub(super) const DEFAULT_TOOLS: &[&str] = &[
    "Read",
    "Glob",
    "Grep",
    "Skill",
    "Agent",
    "TaskCreate",
    "TaskUpdate",
    "TaskGet",
    "TaskList",
    "TaskStop",
    "TodoWrite",
];
pub(super) const EXPLICIT_TOOLS: &[&str] = &["Write", "Edit", "Bash", "WebFetch", "WebSearch"];
const FILE_CREATING_TOOLS: &[&str] = &["Write", "Edit"];

pub(super) fn grant_tool(grant: &str) -> &str {
    grant.split_once('(').map_or(grant, |(tool, _)| tool)
}

pub(super) fn tool_granted(options: &Arguments, tool: &str) -> bool {
    options
        .allow_tools
        .iter()
        .any(|grant| grant_tool(grant).eq_ignore_ascii_case(tool))
}

pub(super) fn case_tool_available(options: &Arguments, case: &Case, tool: &str) -> bool {
    let name = grant_tool(tool);
    DEFAULT_TOOLS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(name))
        || tool_granted(options, name)
        || options.allow_tools.iter().any(|grant| {
            grant
                .strip_suffix('*')
                .is_some_and(|server| server.ends_with("__") && name.starts_with(server))
        })
        || case.mocks.as_ref().is_ok_and(|mocks| mocks.answers(name))
}

pub(super) fn tool_disallowed(options: &Arguments, case: &Case, tool: &str) -> bool {
    case.deny_tools
        .iter()
        .chain(&options.disallow_tools)
        .any(|denied| denied.eq_ignore_ascii_case(tool))
}

pub(super) fn warn_ungranted_file_graders(options: &Arguments, case: &Case) {
    let mut denied_tools = Vec::new();
    for &tool in FILE_CREATING_TOOLS {
        if tool_disallowed(options, case, tool) {
            denied_tools.push(tool);
        } else if tool_granted(options, tool) {
            return;
        }
    }
    let guidance = match denied_tools.as_slice() {
        [] => "To let the model create a file, grant Write or Edit with --allow-tools.".into(),
        [tool] => format!(
            "{tool} is disallowed. Grant a file-creating tool that the case permits, or update the tool exclusions."
        ),
        tools => format!(
            "Disallowed tools include {}. Grant a file-creating tool that the case permits, or update the tool exclusions.",
            tools.join(", ")
        ),
    };
    for grader in &case.graders {
        if matches!(grader.kind, GraderKind::FileExists { expected: true, .. }) {
            eprintln!(
                "Case {:?}, grader {:?} expects a new file. The run has no tool that can create it. Plugin hooks can still create files. {guidance}",
                case.name, grader.name
            );
        }
    }
}

pub(super) fn mcp_tool_rule(rule: &str) -> bool {
    let Some((server, tool)) = rule
        .strip_prefix("mcp__")
        .and_then(|name| name.split_once("__"))
    else {
        return false;
    };
    noa_code_tools::mcp::valid_name(server)
        && (tool == "*" || noa_code_tools::mcp::valid_name(tool))
}
