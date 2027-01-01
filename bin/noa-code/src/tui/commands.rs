use super::command_help::command_help;
use super::text::safe_text;
use noa_code_tools::ContextFiles;

pub(super) const HELP: &str =
    "Enter send  ·  Alt+Enter or Ctrl+J newline  ·  ↑↓ history  ·  /help commands";
pub(super) const COMMAND_GROUPS: &[(&str, &[&str])] = &[
    (
        "Inspect",
        &[
            "/status",
            "/doctor",
            "/debug",
            "/context",
            "/usage",
            "/diff",
            "/review",
            "/security-review",
            "/btw",
            "/tasks",
            "/workflows",
            "/focus",
        ],
    ),
    (
        "Settings",
        &[
            "/config",
            "/keybindings",
            "/terminal-setup",
            "/tui",
            "/scroll-speed",
            "/hooks",
            "/memory",
        ],
    ),
    (
        "Model",
        &["/model", "/advisor", "/effort", "/fast", "/autocompact"],
    ),
    ("Workspace", &["/init", "/cd", "/add-dir", "/mcp"]),
    ("Access", &["/permissions", "/plan"]),
    (
        "Agents",
        &[
            "/agents",
            "/team",
            "/skills",
            "/skill",
            "/skill-doctor",
            "/reload-skills",
            "/plugin",
            "/reload-plugins",
        ],
    ),
    ("Schedule", &["/loop"]),
    (
        "Sessions",
        &[
            "/sessions",
            "/resume",
            "/rename",
            "/color",
            "/clear",
            "/branch",
            "/bg",
            "/fork",
            "/subtask",
            "/rewind",
            "/compact",
            "/handoff",
        ],
    ),
    ("Save", &["/copy", "/save", "/export"]),
    ("Leave", &["/exit"]),
];
pub(super) const COMMANDS: &[&str] = &[
    "/help",
    "/focus",
    "/tui",
    "/scroll-speed",
    "/init",
    "/release-notes",
    "/restart",
    "/update",
    "/team-onboarding",
    "/insights",
    "/powerup",
    "/status",
    "/statusline",
    "/setup-bedrock",
    "/setup-vertex",
    "/doctor",
    "/debug",
    "/checkup",
    "/config",
    "/keybindings",
    "/terminal-setup",
    "/theme",
    "/hooks",
    "/memory",
    "/import",
    "/output-style",
    "/settings",
    "/model",
    "/advisor",
    "/mcp",
    "/ide",
    "/agents",
    "/permissions",
    "/sandbox",
    "/auto-mode-setup",
    "/allowed-tools",
    "/plan",
    "/effort",
    "/fast",
    "/autocompact",
    "/diff",
    "/review",
    "/security-review",
    "/skill",
    "/skills",
    "/skill-doctor",
    "/reload-skills",
    "/plugin",
    "/reload-plugins",
    "/sessions",
    "/list-agents",
    "/peers",
    "/tasks",
    "/workflows",
    "/deep-research",
    "/workflow-authoring",
    "/bg",
    "/fork",
    "/subtask",
    "/team",
    "/bashes",
    "/loop",
    "/proactive",
    "/resume",
    "/rename",
    "/color",
    "/continue",
    "/clear",
    "/reset",
    "/new",
    "/branch",
    "/rewind",
    "/checkpoint",
    "/undo",
    "/compact",
    "/context",
    "/usage",
    "/cost",
    "/stats",
    "/btw",
    "/recap",
    "/goal",
    "/copy",
    "/add-dir",
    "/cd",
    "/handoff",
    "/save",
    "/export",
    "/exit",
    "/quit",
    "/background",
    "/plugins",
    "/marketplace",
    "/heapdump",
];

pub(super) const UNLISTED_COMMANDS: &[&str] =
    &["/background", "/plugins", "/marketplace", "/heapdump"];

pub(crate) fn chat_command_available(
    command: &str,
    skills: &ContextFiles,
    mcp: Option<&crate::mcp::Connections>,
) -> bool {
    COMMANDS.contains(&command)
        || command.strip_prefix('/').is_some_and(|name| {
            skills.user_skill(name)
                || mcp.is_some_and(|mcp| {
                    mcp.prompt_commands().iter().any(|prompt| prompt == name)
                        || mcp.skill_commands().iter().any(|(skill, _)| skill == name)
                })
        })
}

pub(crate) fn skills_report(
    files: &ContextFiles,
    mcp: &crate::mcp::Connections,
    selected_skill: Option<&str>,
) -> String {
    let mut lines: Vec<_> = files
        .skills()
        .map(|(name, description)| {
            let selected = if selected_skill == Some(name.as_str()) {
                " (selected)"
            } else {
                ""
            };
            let hint = files
                .skill_argument_hint(&name)
                .filter(|hint| !hint.is_empty())
                .map_or_else(String::new, |hint| format!(" {}", safe_text(&hint)));
            format!("{name}{hint}{selected}  {}", safe_text(&description))
        })
        .collect();
    lines.extend(
        mcp.skill_commands()
            .into_iter()
            .map(|(name, description)| format!("{name}  {}", safe_text(&description))),
    );
    if lines.is_empty() {
        return "No skills available. Add one as .claude/skills/<name>/SKILL.md in this project, or under skills/<name>/SKILL.md in your personal configuration folder (~/.claude by default).".into();
    }
    lines.join("\n")
}

pub(super) const SDK_BUILTIN_COMMANDS: &[&str] = &[
    "init",
    "context",
    "doctor",
    "debug",
    "skill-doctor",
    "cost",
    "stats",
    "usage",
    "config",
    "goal",
    "output-style",
    "mcp",
    "ide",
    "model",
    "advisor",
    "effort",
    "fast",
    "autocompact",
    "compact",
    "clear",
    "reload-skills",
    "reload-plugins",
];

pub(crate) fn sdk_builtin_command(name: &str) -> bool {
    match name {
        "doctor" | "checkup" => crate::doctor::enabled(),
        _ => SDK_BUILTIN_COMMANDS.contains(&name),
    }
}

pub(crate) fn sdk_builtin_commands() -> impl Iterator<Item = serde_json::Value> {
    let enabled = SDK_BUILTIN_COMMANDS
        .iter()
        .copied()
        .filter(|name| *name != "doctor" || crate::doctor::enabled());
    enabled.map(|name| {
        let help = command_help(name, true);
        let description = help.lines().nth(1).unwrap_or_default();
        let argument_hint = help
            .lines()
            .next()
            .and_then(|usage| usage.split_once(' '))
            .map_or("", |(_, arguments)| arguments);
        serde_json::json!({"name":name,"description":description,"argumentHint":argument_hint,"builtin":true})
    })
}

pub(crate) fn clear_command(prompt: &str) -> Option<&str> {
    clear_invocation(prompt).map(|(_, argument)| argument)
}

pub(crate) fn clear_invocation(prompt: &str) -> Option<(&'static str, &str)> {
    let (command, argument) = split_command(prompt);
    match command {
        "/clear" => Some(("clear", argument)),
        "/reset" => Some(("reset", argument)),
        "/new" => Some(("new", argument)),
        _ => None,
    }
}

pub(crate) fn leaves_closed_conversation(command: &str) -> bool {
    clear_command(command).is_some() || matches!(command, "/resume" | "/continue")
}

pub(crate) fn branch_command(prompt: &str) -> Option<&str> {
    let (command, argument) = split_command(prompt);
    (command == "/branch").then_some(argument)
}

pub(crate) fn color_command(prompt: &str) -> Option<&str> {
    let (command, argument) = split_command(prompt);
    (command == "/color").then_some(argument)
}

pub(crate) fn rewind_command(prompt: &str) -> Option<(&str, &str)> {
    let (command, argument) = split_command(prompt);
    matches!(command, "/rewind" | "/undo" | "/checkpoint").then_some((command, argument))
}

pub(crate) fn compact_command(prompt: &str) -> Option<&str> {
    let (command, argument) = split_command(prompt);
    (command == "/compact").then_some(argument)
}

pub(crate) fn context_command(prompt: &str) -> Option<bool> {
    let (command, argument) = split_command(prompt);
    (command == "/context").then_some(argument == "all")
}

pub(crate) fn side_question(prompt: &str) -> Option<&str> {
    let (command, argument) = split_command(prompt);
    (command == "/btw").then_some(argument)
}

pub(crate) fn copy_command(prompt: &str) -> Option<&str> {
    let (command, argument) = split_command(prompt);
    (command == "/copy").then_some(argument)
}

pub(crate) fn add_dir_command(prompt: &str) -> Option<&str> {
    let (command, argument) = split_command(prompt);
    (command == "/add-dir").then_some(argument)
}

pub(crate) fn cd_command(prompt: &str) -> Option<&str> {
    let (command, argument) = split_command(prompt);
    (command == "/cd").then_some(argument)
}

pub(crate) fn builtin_command(command: &str) -> bool {
    COMMANDS.contains(&command)
}

pub(crate) fn split_command(prompt: &str) -> (&str, &str) {
    let prompt = prompt.trim();
    let (command, argument) = prompt
        .split_once(char::is_whitespace)
        .unwrap_or((prompt, ""));
    (command, argument.trim())
}

pub(crate) fn reload_skills_command(prompt: &str) -> Option<&str> {
    let (command, argument) = split_command(prompt);
    (command == "/reload-skills").then_some(argument)
}

pub(crate) fn reload_plugins_command(prompt: &str) -> Option<&str> {
    let (command, argument) = split_command(prompt);
    (command == "/reload-plugins").then_some(argument)
}

pub(crate) fn skill_command(prompt: &str) -> Option<(&str, &str)> {
    let (command, args) = split_command(prompt);
    let name = command.strip_prefix('/')?;
    (!COMMANDS.contains(&command) && crate::plugins::slash_command(prompt).is_none())
        .then_some((name, args))
}

pub(crate) fn agents_notice(prompt: &str) -> Option<&'static str> {
    (split_command(prompt).0 == "/agents").then_some(concat!(
        "Ask noa-code to create or update a subagent, or edit its Markdown definition.\n",
        "  Project: .claude/agents/\n",
        "  Personal: ~/.claude/agents/ (or agents/ in CLAUDE_CONFIG_DIR)\n",
        "https://code.claude.com/docs/en/sub-agents"
    ))
}
