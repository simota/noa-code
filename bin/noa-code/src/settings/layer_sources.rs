use std::path::{Path, PathBuf};

use noa_code_agent::InstructionSources;
use serde_json::{Map, Value};

use super::local;
use super::local::LocalSettings;

pub(super) struct SettingsLayer<'a> {
    pub(super) source: &'static str,
    pub(super) path: PathBuf,
    pub(super) root: Option<&'a Path>,
    pub(super) personal_file: Option<&'a LocalSettings>,
}

pub(super) fn use_project_settings(
    cwd: &Path,
    user: Option<&Path>,
    sources: InstructionSources,
) -> bool {
    sources.project
        && !(sources.user
            && user.is_some_and(|dir| {
                let project = cwd.join(".claude");
                dir == project || dir.canonicalize().is_ok_and(|path| path == project)
            }))
}

pub(super) fn file_layers<'a>(
    cwd: &'a Path,
    user: Option<&Path>,
    sources: InstructionSources,
    local: Option<&'a LocalSettings>,
) -> impl Iterator<Item = SettingsLayer<'a>> {
    [
        user.filter(|_| sources.user).map(|dir| SettingsLayer {
            source: "userSettings",
            path: crate::paths::user_settings_path(dir),
            root: None,
            personal_file: None,
        }),
        use_project_settings(cwd, user, sources).then(|| SettingsLayer {
            source: "projectSettings",
            path: cwd.join(".claude/settings.json"),
            root: Some(cwd),
            personal_file: None,
        }),
        local
            .filter(|local| local.root != cwd)
            .map(|_| SettingsLayer {
                source: "localSettings",
                path: cwd.join(local::FILE),
                root: Some(cwd),
                personal_file: None,
            }),
        local.map(|local| SettingsLayer {
            source: "localSettings",
            path: local.root.join(local::FILE),
            root: Some(&local.root),
            personal_file: Some(local),
        }),
    ]
    .into_iter()
    .flatten()
}

pub(crate) fn inspect_file_layers(
    cwd: &Path,
    user: Option<&Path>,
    sources: InstructionSources,
    mut inspect: impl FnMut(&Path, Option<&Path>),
) {
    let local = sources.local.then(|| LocalSettings::for_workspace(cwd));
    for layer in file_layers(cwd, user, sources, local.as_ref()) {
        inspect(&layer.path, layer.root);
    }
}

pub(super) fn hook_source_label(source: &str) -> &'static str {
    match source {
        "userSettings" | "user_settings" => "User settings",
        "projectSettings" | "project_settings" => "Project settings",
        "localSettings" | "local_settings" => "Local settings",
        _ => unreachable!("native settings file source"),
    }
}

pub(super) fn env_text<'a>(layer: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    layer
        .get("env")
        .and_then(Value::as_object)
        .and_then(|env| env.get(key))
        .and_then(Value::as_str)
}

pub(super) fn is_true(layer: &Map<String, Value>, key: &str) -> bool {
    layer.get(key).and_then(Value::as_bool) == Some(true)
}
