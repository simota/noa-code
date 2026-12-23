use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

use regex::{Captures, Regex};

pub(super) fn expand_directories(
    text: &str,
    project: &Path,
    skill: &Path,
    plugin: Option<&Path>,
) -> String {
    static PATHS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\$\{CLAUDE_(SKILL_DIR|PROJECT_DIR|PLUGIN_ROOT)\}")
            .expect("valid skill directory pattern")
    });
    PATHS
        .replace_all(text, |field: &Captures<'_>| {
            match &field[1] {
                "SKILL_DIR" => Some(skill),
                "PROJECT_DIR" => Some(project),
                _ => plugin,
            }
            .map_or_else(
                || field[0].to_owned(),
                |path| path.to_string_lossy().into_owned(),
            )
        })
        .into_owned()
}

pub(super) fn expand(
    body: &str,
    arguments: &str,
    root: &Path,
    skill_dir: &Path,
    plugin: Option<(&Path, &BTreeMap<String, String>)>,
) -> (String, Vec<(Range<usize>, String)>) {
    static SHELL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?m)^[ \t]*```![ \t]*\r?\n((?s:.*?))^[ \t]*```[ \t]*\r?$|(?:^|\s)(!`([^`\r\n]+)`)",
        )
        .expect("valid skill shell pattern")
    });
    static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\$ARGUMENTS\[(\d+)\]|\$ARGUMENTS\b|\$(\d+)\b|\$\{CLAUDE_(SKILL_DIR|PROJECT_DIR|PLUGIN_ROOT)\}|\$\{user_config\.([A-Za-z_][A-Za-z0-9_]*)\}")
            .expect("valid skill placeholder pattern")
    });
    let indexed: Vec<&str> = arguments.split_whitespace().collect();
    let mut used_arguments = false;
    let mut substitute = |text: &str| {
        PLACEHOLDER
            .replace_all(text, |field: &Captures<'_>| {
                if let Some(option) = field.get(4) {
                    return plugin
                        .and_then(|(_, values)| values.get(option.as_str()).cloned())
                        .unwrap_or_else(|| field[0].to_owned());
                }
                if let Some(directory) = field.get(3) {
                    let path = match directory.as_str() {
                        "SKILL_DIR" => Some(skill_dir),
                        "PROJECT_DIR" => Some(root),
                        _ => plugin.map(|(root, _)| root),
                    };
                    return path.map_or_else(
                        || field[0].to_owned(),
                        |path| path.to_string_lossy().into_owned(),
                    );
                }
                if let Some(index) = field.get(1).or_else(|| field.get(2)) {
                    if let Ok(index) = index.as_str().parse::<usize>()
                        && let Some(value) = indexed.get(index)
                    {
                        used_arguments = true;
                        return (*value).to_owned();
                    }
                    return field[0].to_owned();
                }
                used_arguments = true;
                arguments.to_owned()
            })
            .into_owned()
    };
    let mut rendered = String::new();
    let mut commands = Vec::new();
    let mut previous = 0;
    for captures in SHELL.captures_iter(body) {
        let (placeholder, command) = if let Some(fenced) = captures.get(1) {
            (captures.get(0).expect("fenced placeholder"), fenced)
        } else {
            (
                captures.get(2).expect("inline placeholder"),
                captures.get(3).expect("inline command"),
            )
        };
        if command.as_str().trim().is_empty()
            || plugin.is_some() && command.as_str().contains("${user_config.")
        {
            continue;
        }
        rendered.push_str(&substitute(&body[previous..placeholder.start()]));
        let start = rendered.len();
        rendered.push_str(&substitute(placeholder.as_str()));
        commands.push((start..rendered.len(), substitute(command.as_str().trim())));
        previous = placeholder.end();
    }
    rendered.push_str(&substitute(&body[previous..]));
    if !used_arguments && !arguments.is_empty() {
        rendered.push_str("\n\nARGUMENTS: ");
        rendered.push_str(arguments);
    }
    (rendered, commands)
}
