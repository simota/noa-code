use std::cmp::Reverse;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use noa_code_tools::{LocalPlugin, PermissionRules, PluginPromptCost};
use serde_json::Value;

use crate::tui;

use super::{Scope, Store, skills_dir};

pub(super) struct Source {
    pub plugin: LocalPlugin,
    pub id: String,
    pub version: Option<String>,
}

pub(super) fn show(
    name: &str,
    store: Store<'_>,
    config: Option<&Path>,
    inline: &[PathBuf],
    rules: &PermissionRules,
    trust_project: bool,
    allow_skills_directory: bool,
) -> Result<(), String> {
    let source = resolve(
        name,
        store,
        config,
        inline,
        rules,
        trust_project,
        allow_skills_directory,
    )?;
    let source = source.ok_or_else(|| {
        format!(
            "Plugin {name:?} not found. Run noa-code plugin list or use --plugin-dir <path> to inspect a local plugin."
        )
    })?;
    source
        .write(rules, io::stdout().lock())
        .map_err(|error| error.to_string())
}

pub(super) fn resolve(
    name: &str,
    store: Store<'_>,
    config: Option<&Path>,
    inline: &[PathBuf],
    rules: &PermissionRules,
    trust_project: bool,
    allow_skills_directory: bool,
) -> Result<Option<Source>, String> {
    let mut source = if let Some(source) = from_directories(name, None, inline, rules) {
        Some(source)
    } else if config.is_some() {
        store.installed_details(name)?
    } else {
        None
    };
    if source.is_none() && allow_skills_directory {
        for (path, scope) in store.skills_locations(trust_project) {
            let roots = skills_dir::directories(&path, scope, rules).map_err(|error| {
                format!(
                    "Cannot read the {} skills directory: {error}",
                    scope.label()
                )
            })?;
            source = from_directories(name, Some(scope), &roots, rules);
            if source.is_some() {
                break;
            }
        }
    }
    Ok(source)
}

fn from_directories(
    requested: &str,
    scope: Option<Scope>,
    roots: &[PathBuf],
    rules: &PermissionRules,
) -> Option<Source> {
    let origin = if scope.is_some() {
        skills_dir::ORIGIN
    } else {
        "inline"
    };
    let (name, qualified) = requested
        .split_once('@')
        .map_or((requested, None), |(name, origin)| (name, Some(origin)));
    if qualified.is_some_and(|source| source != origin) || roots.is_empty() {
        return None;
    }
    let (plugins, _, _) = if let Some(scope) = scope {
        LocalPlugin::discover_skills_directory(roots, rules, scope == Scope::Project, |_, _| true)
    } else {
        LocalPlugin::discover_inline(roots, rules, |_, _| true)
    };
    plugins
        .into_iter()
        .find(|plugin| plugin.name() == name)
        .map(|plugin| Source {
            id: format!("{name}@{origin}"),
            plugin,
            version: None,
        })
}

impl Source {
    fn write(&self, rules: &PermissionRules, mut output: impl Write) -> io::Result<()> {
        write!(output, "{}", tui::safe_text(self.plugin.display_name()))?;
        if let Some(version) = self.version.as_deref().or_else(|| self.plugin.version()) {
            write!(output, " {}", tui::safe_text(version))?;
        }
        writeln!(output)?;
        if let Some(description) = self.plugin.description() {
            writeln!(output, "  Description: {}", tui::safe_text(description))?;
        }
        writeln!(output, "  Source: {}\n", tui::safe_text(&self.id))?;
        write_inventory(
            &self.plugin,
            rules,
            !self.id.ends_with("@skills-dir"),
            ("Component inventory", "Skills"),
            output,
        )
    }
}

pub(super) fn install_inventory(plugin: &LocalPlugin, rules: &PermissionRules) -> String {
    let mut output = Vec::new();
    write_inventory(
        plugin,
        rules,
        true,
        ("Will install", "Skills and commands"),
        &mut output,
    )
    .expect("writing into a byte vector succeeds");
    String::from_utf8(output).expect("inventory output is UTF-8")
}

pub(super) fn marketplace_inventory(entry: &Value) -> String {
    let mut rows = Vec::new();
    for (field, label) in [
        ("commands", "Commands"),
        ("skills", "Skills"),
        ("agents", "Agents"),
        ("hooks", "Hooks"),
        ("mcpServers", "MCP servers"),
        ("lspServers", "LSP servers"),
    ] {
        let Some(value) = entry.get(field) else {
            continue;
        };
        let declarations = value
            .as_array()
            .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
        let names: Vec<_> = declarations
            .iter()
            .filter_map(Value::as_object)
            .flat_map(|object| {
                object
                    .keys()
                    .map(|name| tui::safe_text(&tui::strip_terminal_escapes(name)))
            })
            .collect();
        let paths = declarations
            .iter()
            .filter(|value| value.is_string())
            .count();
        let mut items = names;
        if paths > 0 {
            let noun = if paths == 1 {
                "reference"
            } else {
                "references"
            };
            items.push(format!("{paths} file or directory {noun}"));
        }
        if !items.is_empty() {
            rows.push(format!("  {label} · {}", items.join(", ")));
        }
    }
    if rows.is_empty() {
        "Component summary unavailable before installation.".into()
    } else {
        format!("Declared by the marketplace\n{}", rows.join("\n"))
    }
}

fn write_inventory(
    plugin: &LocalPlugin,
    rules: &PermissionRules,
    include_root_skill: bool,
    (heading, skills_label): (&str, &str),
    mut output: impl Write,
) -> io::Result<()> {
    let mut inventory = plugin.prompt_inventory(rules, include_root_skill);
    writeln!(output, "{heading}")?;
    section(
        &mut output,
        skills_label,
        inventory.skills.iter().map(|cost| cost.name.as_str()),
        "",
    )?;
    section(
        &mut output,
        "Agents",
        inventory.agents.iter().map(|cost| cost.name.as_str()),
        "",
    )?;
    section(
        &mut output,
        "Hooks",
        plugin.hooks().keys().map(String::as_str),
        "harness-only",
    )?;
    section(
        &mut output,
        "MCP servers",
        plugin.mcp_servers().keys().map(String::as_str),
        "tool schemas resolved at runtime",
    )?;
    section(
        &mut output,
        "LSP servers",
        plugin.lsp_servers().keys().map(String::as_str),
        "no model context cost",
    )?;
    let always_on: usize = inventory
        .skills
        .iter()
        .chain(&inventory.agents)
        .map(|cost| cost.always_on)
        .sum();
    writeln!(
        output,
        "\nProjected token cost\n  Always-on:   ~{always_on} tok   added to every session"
    )?;
    if inventory.skills.is_empty() && inventory.agents.is_empty() {
        return Ok(());
    }
    inventory.skills.sort_by_key(|cost| Reverse(cost.always_on));
    inventory.agents.sort_by_key(|cost| Reverse(cost.always_on));
    let costs = inventory.skills.iter().chain(&inventory.agents);
    let width = costs
        .clone()
        .map(|cost| cost.name.chars().count())
        .max()
        .unwrap_or_default()
        .max("component".len());
    writeln!(
        output,
        "\nPer-component (rounded)\n  {:width$}  {:>9}  {:>9}",
        "component", "always-on", "on-invoke"
    )?;
    for PluginPromptCost {
        name,
        always_on,
        on_invoke,
    } in costs
    {
        writeln!(
            output,
            "  {:width$}  {:>9}  {:>9}",
            tui::safe_text(name),
            rounded(*always_on),
            rounded(*on_invoke)
        )?;
    }
    writeln!(
        output,
        "\n  On-invoke tokens are estimated for each invocation. Actual usage may vary."
    )
}

fn section<'a>(
    output: &mut impl Write,
    label: &str,
    names: impl Iterator<Item = &'a str>,
    note: &str,
) -> io::Result<()> {
    let names: Vec<_> = names
        .map(|name| tui::safe_text(&tui::strip_terminal_escapes(name)))
        .collect();
    write!(output, "  {label} ({})", names.len())?;
    if !names.is_empty() {
        write!(output, "  {}", names.join(", "))?;
        if !note.is_empty() {
            write!(output, "  ({note})")?;
        }
    }
    writeln!(output)
}

fn rounded(tokens: usize) -> String {
    if tokens < 20 {
        "< 20".into()
    } else {
        format!("~{}", (tokens + 5) / 10 * 10)
    }
}
