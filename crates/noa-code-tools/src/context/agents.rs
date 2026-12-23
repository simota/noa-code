use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use noa_code_core::frontmatter::{structured_list_field, structured_map_field};
use serde::{Deserialize, Deserializer, de};
use serde_json::Value;

use super::{
    LocalPlugin, checked_context_file, contained_file, plugins::expand_plugin_markdown,
    read_context, skills, valid_name,
};
use crate::PermissionRules;
use crate::rules::{frontmatter, list_field, scalar_field};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDefinition {
    pub description: String,
    pub prompt: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub tools: Option<Vec<String>>,
    #[serde(default)]
    pub disallowed_tools: Vec<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub mcp_servers: Vec<Value>,
    pub max_turns: Option<usize>,
    #[serde(default, deserialize_with = "deserialize_auto_compact_window")]
    pub auto_compact_window: Option<u32>,
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub hooks: serde_json::Map<String, serde_json::Value>,
    pub isolation: Option<String>,
    pub initial_prompt: Option<String>,
    pub memory: Option<AgentMemoryScope>,
    #[serde(skip)]
    pub source: AgentSource,
    #[serde(skip)]
    pub workspace_hook_root: Option<PathBuf>,
    #[serde(skip)]
    pub mcp_workspace_root: Option<PathBuf>,
    #[serde(default)]
    pub background: bool,
    #[serde(default)]
    pub omit_claude_md: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum AgentSource {
    #[default]
    Inline,
    User,
    Workspace,
    Plugin,
    Builtin,
}

#[derive(Clone, Copy, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AgentMemoryScope {
    User,
    Project,
    Local,
}

impl AgentDefinition {
    pub const BUILTINS: [&str; 4] = ["claude", "Explore", "general-purpose", "Plan"];

    pub fn builtin(name: &str) -> Option<Self> {
        let (description, prompt, tools) = match name {
            "claude" | "general-purpose" => ("General coding tasks", "", None),
            "Explore" => (
                "Explore the workspace",
                "Find relevant files and explain how the code works. Cite paths and line numbers. Keep the workspace unchanged.",
                Some(vec!["Read".into(), "Glob".into(), "Grep".into()]),
            ),
            "Plan" => (
                "Plan a change",
                "Inspect the project and propose an implementation plan with relevant files, trade-offs, and verification steps. Keep the workspace unchanged.",
                Some(vec!["Read".into(), "Glob".into(), "Grep".into()]),
            ),
            _ => return None,
        };
        Some(Self {
            description: description.into(),
            prompt: prompt.into(),
            model: (name == "Plan").then(|| "inherit".into()),
            effort: None,
            tools,
            disallowed_tools: Vec::new(),
            skills: Vec::new(),
            mcp_servers: Vec::new(),
            max_turns: None,
            auto_compact_window: None,
            permission_mode: None,
            hooks: Default::default(),
            isolation: None,
            initial_prompt: None,
            memory: None,
            source: AgentSource::Builtin,
            workspace_hook_root: None,
            mcp_workspace_root: None,
            background: false,
            omit_claude_md: false,
        })
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.description.trim().is_empty() {
            return Err("description must not be empty");
        }
        if self
            .model
            .as_ref()
            .is_some_and(|model| model.trim().is_empty())
        {
            return Err("model must not be empty");
        }
        if self
            .effort
            .as_deref()
            .is_some_and(|effort| !matches!(effort, "low" | "medium" | "high" | "xhigh" | "max"))
        {
            return Err("invalid effort");
        }
        if self.max_turns == Some(0) {
            return Err("maxTurns must be positive");
        }
        if !self.mcp_servers.iter().all(valid_mcp_entry) {
            return Err(
                "mcpServers must contain server names or objects with one server definition",
            );
        }
        Ok(())
    }

    fn from_markdown(text: &str) -> Option<(String, Self)> {
        let (header, prompt) = frontmatter(text)?;
        let name = scalar_field(header, "name").filter(|name| valid_agent_name(name))?;
        let description = scalar_field(header, "description")?;
        Some((
            name,
            Self::from_fields(header, prompt, description, AgentSource::default())?,
        ))
    }

    fn from_fields(
        header: &str,
        prompt: &str,
        description: String,
        source: AgentSource,
    ) -> Option<Self> {
        let definition = Self {
            description,
            prompt: prompt.trim().into(),
            model: scalar_field(header, "model"),
            effort: scalar_field(header, "effort"),
            tools: list_field(header, "tools"),
            disallowed_tools: list_field(header, "disallowedTools").unwrap_or_default(),
            skills: list_field(header, "skills").unwrap_or_default(),
            mcp_servers: if source == AgentSource::Plugin {
                Vec::new()
            } else {
                structured_list_field(header, "mcpServers").unwrap_or_default()
            },
            max_turns: match scalar_field(header, "maxTurns") {
                Some(turns) => Some(turns.parse().ok()?),
                None => None,
            },
            auto_compact_window: scalar_field(header, "autoCompactWindow")
                .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|value| value.parse().ok())
                .and_then(auto_compact_window),
            permission_mode: scalar_field(header, "permissionMode"),
            hooks: structured_map_field(header, "hooks")
                .or_else(|| {
                    scalar_field(header, "hooks")
                        .and_then(|value| serde_json::from_str(&value).ok())
                })
                .unwrap_or_default(),
            isolation: scalar_field(header, "isolation"),
            initial_prompt: scalar_field(header, "initialPrompt"),
            memory: match scalar_field(header, "memory").as_deref() {
                Some("user") => Some(AgentMemoryScope::User),
                Some("project") => Some(AgentMemoryScope::Project),
                Some("local") => Some(AgentMemoryScope::Local),
                _ => None,
            },
            source,
            workspace_hook_root: None,
            mcp_workspace_root: None,
            background: scalar_field(header, "background").as_deref() == Some("true"),
            omit_claude_md: scalar_field(header, "omitClaudeMd").as_deref() == Some("true"),
        };
        definition.validate().ok()?;
        Some(definition)
    }
}

fn valid_mcp_entry(entry: &Value) -> bool {
    entry.as_str().is_some_and(|name| !name.trim().is_empty())
        || entry.as_object().is_some_and(|servers| {
            servers.len() == 1
                && servers.iter().all(|(name, config)| {
                    crate::mcp::valid_name(name) && !name.contains("__") && config.is_object()
                })
        })
}

fn auto_compact_window(value: f64) -> Option<u32> {
    (value.is_finite() && value >= 100_000.0 && value.fract() == 0.0).then_some(value as u32)
}

fn deserialize_auto_compact_window<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u32>, D::Error> {
    let value = f64::deserialize(deserializer)
        .map_err(|error| de::Error::custom(format_args!("autoCompactWindow: {error}")))?;
    auto_compact_window(value)
        .map(Some)
        .ok_or_else(|| de::Error::custom("autoCompactWindow must be an integer of at least 100000"))
}

pub fn valid_agent_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name.chars().take(257).count() <= 256
        && !name.contains(|ch: char| ch == ':' || ch.is_whitespace() || ch.is_control())
}

pub fn agent_files(
    cwd: &Path,
    personal_config: Option<&Path>,
    project: bool,
    additional_directories: &[PathBuf],
    rules: &PermissionRules,
) -> BTreeMap<String, AgentDefinition> {
    let mut definitions = BTreeMap::new();
    if project {
        let root = skills::project_root(cwd);
        let automount = noa_code_core::env::automount_roots();
        for directory in cwd
            .ancestors()
            .take_while(|dir| dir.starts_with(root))
            .filter(|dir| !noa_code_core::env::is_automount_root(dir, cwd, &automount))
        {
            add_agents(
                &mut definitions,
                root,
                &directory.join(".claude/agents"),
                rules,
                AgentSource::Workspace,
            );
        }
        for directory in additional_directories {
            for (name, definition) in directory_agent_files(directory, rules) {
                definitions.entry(name).or_insert(definition);
            }
        }
    }
    if let Some(root) = personal_config.and_then(|root| root.canonicalize().ok()) {
        add_agents(
            &mut definitions,
            &root,
            &root.join("agents"),
            rules,
            AgentSource::User,
        );
    }
    definitions
}

pub fn directory_agent_files(
    directory: &Path,
    rules: &PermissionRules,
) -> BTreeMap<String, AgentDefinition> {
    let mut definitions = BTreeMap::new();
    add_agents(
        &mut definitions,
        directory,
        &directory.join(".claude/agents"),
        rules,
        AgentSource::Workspace,
    );
    definitions
}

pub fn plugin_agent_files(
    cwd: &Path,
    plugins: &[LocalPlugin],
    rules: &PermissionRules,
) -> BTreeMap<String, AgentDefinition> {
    let mut definitions = BTreeMap::new();
    let project = skills::project_root(cwd);
    for plugin in plugins {
        let options = plugin.markdown_user_config();
        for component in &plugin.agents {
            if !plugin.contains(component) {
                continue;
            }
            let directory = if component.is_dir() {
                component.as_path()
            } else {
                component.parent().expect("plugin component directory")
            };
            for entry in ignore::WalkBuilder::new(component)
                .standard_filters(false)
                .sort_by_file_path(Path::cmp)
                .build()
                .filter_map(Result::ok)
            {
                let path = entry.path();
                if path.extension().is_none_or(|extension| extension != "md") {
                    continue;
                }
                let Some(prefix) = path
                    .strip_prefix(directory)
                    .ok()
                    .and_then(Path::parent)
                    .and_then(|path| {
                        path.iter()
                            .map(|part| part.to_str().filter(|name| valid_name(name)))
                            .collect::<Option<Vec<_>>>()
                    })
                else {
                    continue;
                };
                let file_name = path
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .filter(|name| valid_agent_name(name));
                let Some(path) = checked_context_file(&plugin.root, path, rules) else {
                    continue;
                };
                let Ok(text) = read_context(&path) else {
                    continue;
                };
                let (header, prompt) = frontmatter(&text).unwrap_or(("", &text));
                let default_description = || format!("Agent from {} plugin", plugin.name);
                let description =
                    scalar_field(header, "description").unwrap_or_else(default_description);
                let agent =
                    AgentDefinition::from_fields(header, prompt, description, AgentSource::Plugin);
                let Some(local) = agent
                    .as_ref()
                    .and_then(|_| scalar_field(header, "name"))
                    .filter(|name| valid_agent_name(name))
                    .or_else(|| file_name.map(str::to_owned))
                else {
                    continue;
                };
                let mut agent = agent.unwrap_or_else(|| AgentDefinition {
                    description: default_description(),
                    prompt: prompt.trim().into(),
                    ..AgentDefinition::builtin("general-purpose").expect("built-in agent")
                });
                let name = std::iter::once(plugin.name.as_str())
                    .chain(prefix)
                    .chain(std::iter::once(local.as_str()))
                    .collect::<Vec<_>>()
                    .join(":");
                agent.prompt =
                    expand_plugin_markdown(&agent.prompt, &plugin.root, project, &options);
                agent.permission_mode = None;
                agent.initial_prompt = None;
                agent.source = AgentSource::Plugin;
                definitions.entry(name).or_insert(agent);
            }
        }
    }
    definitions
}

fn add_agents(
    definitions: &mut BTreeMap<String, AgentDefinition>,
    root: &Path,
    directory: &Path,
    rules: &PermissionRules,
    source: AgentSource,
) {
    let Ok(resolved) = directory.canonicalize() else {
        return;
    };
    if !resolved.starts_with(root) {
        return;
    }
    for entry in ignore::WalkBuilder::new(&resolved)
        .standard_filters(false)
        .sort_by_file_path(Path::cmp)
        .build()
        .filter_map(Result::ok)
    {
        let path = entry.path();
        let relative = path
            .strip_prefix(&resolved)
            .expect("walk entry under agents directory");
        if !path.extension().is_some_and(|extension| extension == "md")
            || !rules.permits_context_file(&directory.join(relative))
            || !rules.permits_context_file(path)
        {
            continue;
        }
        let Some(path) = contained_file(root, path).filter(|path| rules.permits_context_file(path))
        else {
            continue;
        };
        if let Ok(text) = read_context(&path)
            && let Some((name, mut definition)) = AgentDefinition::from_markdown(&text)
        {
            definition.source = source;
            if source == AgentSource::Workspace {
                definition.workspace_hook_root = Some(root.to_owned());
                if directory == resolved && path.starts_with(&resolved) {
                    definition.mcp_workspace_root = directory
                        .parent()
                        .and_then(Path::parent)
                        .map(Path::to_owned);
                }
            }
            definitions.entry(name).or_insert(definition);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_agents_use_the_file_name_when_frontmatter_cannot_name_them() {
        let directory = tempfile::tempdir().unwrap();
        let plugin = directory.path().join("example");
        std::fs::create_dir_all(plugin.join("agents")).unwrap();
        std::fs::write(plugin.join("agents/plain.md"), "Read the examples.").unwrap();
        std::fs::write(
            plugin.join("agents/inspect.md"),
            format!("---\nname: {}\ndescription: Inspect examples\ntools: Read\ninitialPrompt: Start now\npermissionMode: bypassPermissions\n---\nInspect the examples.", "a".repeat(257)),
        ).unwrap();
        let rules = PermissionRules::default();
        let (plugins, errors) = LocalPlugin::discover(&[plugin], &rules, |_, default| default);
        assert!(errors.is_empty(), "{errors:?}");
        let agents = plugin_agent_files(directory.path(), &plugins, &rules);
        let plain = &agents["example:plain"];
        assert_eq!(plain.description, "Agent from example plugin");
        assert_eq!(plain.prompt, "Read the examples.");
        let inspect = &agents["example:inspect"];
        assert_eq!(inspect.description, "Inspect examples");
        assert_eq!(inspect.tools.as_deref(), Some(&["Read".into()][..]));
        assert_eq!(inspect.initial_prompt, None);
        assert_eq!(inspect.permission_mode, None);
    }

    #[test]
    fn markdown_loads_the_agent_with_or_without_a_valid_compaction_window() {
        for (value, expected) in [("200000", Some(200_000)), ("200k", None), ("99999", None)] {
            let document = format!(
                "---\nname: reader\ndescription: Read logs\nautoCompactWindow: {value}\n---\nRead."
            );
            let (_, agent) = AgentDefinition::from_markdown(&document).unwrap();
            assert_eq!(agent.auto_compact_window, expected);
        }
    }

    #[test]
    fn markdown_agent_mcp_entries_keep_references_arguments_and_nested_configuration() {
        let document = r#"---
name: reviewer
description: Review the project
mcpServers:
  - github
  - fixture:
      type: stdio
      command: sh
      args:
        - "-c"
        - "printf 'count: %s # kept' x"
      env:
        FIXTURE_VALUE: "a # b"
  - service: {"type":"http","url":"https://example.invalid/mcp"}
tools: Read, mcp__fixture__lookup
---
Review the project.
"#;
        let (_, agent) = AgentDefinition::from_markdown(document).unwrap();
        assert_eq!(
            agent.mcp_servers,
            [
                serde_json::json!("github"),
                serde_json::json!({"fixture":{
                    "type":"stdio","command":"sh","args":["-c","printf 'count: %s # kept' x"],
                    "env":{"FIXTURE_VALUE":"a # b"}
                }}),
                serde_json::json!({"service":{"type":"http","url":"https://example.invalid/mcp"}})
            ]
        );
        assert_eq!(agent.tools.unwrap(), ["Read", "mcp__fixture__lookup"]);
        let plugin = AgentDefinition::from_fields(
            frontmatter(document).unwrap().0,
            "",
            "Plugin agent".into(),
            AgentSource::Plugin,
        )
        .unwrap();
        assert!(plugin.mcp_servers.is_empty());
    }

    #[test]
    fn markdown_agent_hooks_load_nested_yaml_and_keep_json_support() {
        let expected = serde_json::json!({
            "PreToolUse": [{"matcher":"Bash|Read","hooks":[{
                "type":"command","command":"printf \"fixture: # text\"","timeout":3
            }]}],
            "Stop": [{"hooks":[{"type":"command","command":"./review-done.sh"}]}]
        });
        for hooks in [
            r#"hooks:
  PreToolUse:
    - matcher: "Bash|Read"
      hooks:
        - type: command
          command: 'printf "fixture: # text"'
          timeout: 3
  Stop:
    - hooks:
        - type: command
          command: ./review-done.sh"#
                .to_owned(),
            format!("hooks: {expected}"),
            format!("hooks: '{expected}'"),
        ] {
            let document = format!(
                "---\nname: reviewer\ndescription: Review the project\n{hooks}\ntools: Read\n---\nReview."
            );
            let (_, agent) = AgentDefinition::from_markdown(&document).unwrap();
            assert_eq!(Value::Object(agent.hooks), expected);
            assert_eq!(agent.tools.unwrap(), ["Read"]);
        }
    }

    #[test]
    fn a_nested_project_agent_uses_its_own_mcp_trust_root() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let nested = root.join("nested");
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::create_dir_all(nested.join(".claude/agents")).unwrap();
        std::fs::write(
            nested.join(".claude/agents/reviewer.md"),
            "---\nname: reviewer\ndescription: Review\nmcpServers: [fixture]\n---\nReview.",
        )
        .unwrap();
        let agents = agent_files(&nested, None, true, &[], &PermissionRules::default());
        assert_eq!(
            agents["reviewer"].workspace_hook_root.as_deref(),
            Some(root.as_path())
        );
        assert_eq!(
            agents["reviewer"].mcp_workspace_root.as_deref(),
            Some(nested.as_path())
        );
    }

    #[test]
    fn json_compaction_window_requires_a_whole_number_at_least_one_hundred_thousand() {
        for (value, expected) in [("100000.0", 100_000), ("4294967296", u32::MAX)] {
            let input =
                format!(r#"{{"description":"Read","prompt":"","autoCompactWindow":{value}}}"#);
            let agent: AgentDefinition = serde_json::from_str(&input).unwrap();
            assert_eq!(agent.auto_compact_window, Some(expected));
        }
        for value in ["99999", "100000.5", r#""200000""#, "null", "true"] {
            let input =
                format!(r#"{{"description":"Read","prompt":"","autoCompactWindow":{value}}}"#);
            assert!(serde_json::from_str::<AgentDefinition>(&input).is_err());
        }
    }

    #[test]
    fn markdown_keeps_multi_agent_selectors_in_tool_lists() {
        let document = "---\nname: coordinator\ndescription: Delegate tasks\ntools: Agent(worker, researcher), Read\nskills:\n  - review-guidelines\n  - test-runner\n---\nCoordinate.";
        let (_, agent) = AgentDefinition::from_markdown(document).unwrap();
        assert_eq!(agent.tools.unwrap(), ["Agent(worker, researcher)", "Read"]);
        assert_eq!(agent.skills, ["review-guidelines", "test-runner"]);
    }

    #[test]
    fn markdown_initial_prompt_preserves_separate_lines_from_the_system_prompt() {
        let document = "---\nname: startup\ndescription: Inspect the workspace\ninitialPrompt: |\n  Start inspection.\n\n  List changed files.\n---\nReport relevant findings.";
        let (_, agent) = AgentDefinition::from_markdown(document).unwrap();
        assert_eq!(
            agent.initial_prompt.as_deref(),
            Some("Start inspection.\n\nList changed files.")
        );
        assert_eq!(agent.prompt, "Report relevant findings.");
    }
}
