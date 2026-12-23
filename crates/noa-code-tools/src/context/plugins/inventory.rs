use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::{CommandSource, LocalPlugin, PermissionRules, checked_context_file, read_context};
use crate::rules::{frontmatter, scalar_field};

pub struct PluginPromptCost {
    pub name: String,
    pub always_on: usize,
    pub on_invoke: usize,
}

pub struct PluginPromptInventory {
    pub skills: Vec<PluginPromptCost>,
    pub agents: Vec<PluginPromptCost>,
}

impl LocalPlugin {
    pub fn prompt_inventory(
        &self,
        rules: &PermissionRules,
        include_root_skill: bool,
    ) -> PluginPromptInventory {
        let mut skills = BTreeMap::new();
        for (name, path) in component_files(self, &self.commands, rules) {
            if let Some(cost) = estimate_component(self, &name, &path, rules, true) {
                skills.insert(name, cost);
            }
        }
        for (name, command) in &self.named_commands {
            let text = match &command.source {
                CommandSource::Inline(text) => Cow::Borrowed(text.as_ref()),
                CommandSource::File(path) => {
                    let Some(text) = checked_context_file(self.root(), path, rules)
                        .and_then(|path| read_context(&path).ok())
                    else {
                        continue;
                    };
                    Cow::Owned(text)
                }
            };
            let cost = estimate_document(self, name, &text, true, command.description.as_deref());
            skills.insert(name.clone(), cost);
        }
        for directory in &self.skills {
            if !include_root_skill && directory == self.root()
                || !self.contains(directory)
                || !rules.permits_context_file(directory)
            {
                continue;
            }
            let single = directory.join("SKILL.md");
            let roots = if single.is_file() {
                vec![directory.clone()]
            } else {
                child_paths(directory, |path| path.is_dir())
            };
            for root in roots {
                if let Some(name) = root.file_name().and_then(|name| name.to_str())
                    && let Some(cost) =
                        estimate_component(self, name, &root.join("SKILL.md"), rules, true)
                {
                    skills.insert(name.to_owned(), cost);
                }
            }
        }
        let agents: BTreeMap<_, _> = component_files(self, &self.agents, rules)
            .into_iter()
            .filter_map(|(name, path)| {
                let cost = estimate_component(self, &name, &path, rules, false)?;
                Some((name, cost))
            })
            .collect();
        PluginPromptInventory {
            skills: skills.into_values().collect(),
            agents: agents.into_values().collect(),
        }
    }
}

fn child_paths(directory: &Path, include: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut children: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| include(path))
        .collect();
    children.sort();
    children
}

fn component_files(
    plugin: &LocalPlugin,
    paths: &[PathBuf],
    rules: &PermissionRules,
) -> Vec<(String, PathBuf)> {
    let markdown = |path: &Path| {
        path.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            && path.is_file()
    };
    let mut files = Vec::new();
    for path in paths {
        if !plugin.contains(path) || !rules.permits_context_file(path) {
            continue;
        }
        let paths = if path.is_dir() {
            child_paths(path, markdown)
        } else if markdown(path) {
            vec![path.clone()]
        } else {
            continue;
        };
        for path in paths {
            if let Some(name) = path.file_stem().and_then(|name| name.to_str()) {
                files.push((name.to_owned(), path));
            }
        }
    }
    files
}

fn estimate_component(
    plugin: &LocalPlugin,
    name: &str,
    path: &Path,
    rules: &PermissionRules,
    namespace: bool,
) -> Option<PluginPromptCost> {
    let path = checked_context_file(plugin.root(), path, rules)?;
    let text = read_context(&path).ok()?;
    Some(estimate_document(plugin, name, &text, namespace, None))
}

fn estimate_document(
    plugin: &LocalPlugin,
    name: &str,
    text: &str,
    namespace: bool,
    explicit_description: Option<&str>,
) -> PluginPromptCost {
    let (header, body) = frontmatter(text).unwrap_or(("", text));
    let body = body.trim();
    let description = scalar_field(header, "description");
    let when_to_use = scalar_field(header, "when_to_use");
    let description = explicit_description
        .or(description.as_deref())
        .unwrap_or_else(|| body.lines().next().unwrap_or(""));
    let name_length = name.encode_utf16().count();
    let prefix_length = if namespace {
        plugin.name().encode_utf16().count() + 1
    } else {
        0
    };
    let description_length = description.encode_utf16().count();
    let when_length = when_to_use
        .as_deref()
        .map_or(0, |value| value.encode_utf16().count());
    PluginPromptCost {
        name: name.to_owned(),
        always_on: (prefix_length + name_length + description_length + when_length).div_ceil(4),
        on_invoke: (body.encode_utf16().count() + 2) / 4,
    }
}
