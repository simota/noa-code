use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use noa_code_agent::InstructionSources;
use serde_json::{Map, Value};

use super::layer_sources::file_layers;
use super::local;
use super::local::{LocalSettings, update_settings_file};
use super::permission_files::PermissionFiles;
use super::settings_files::{object, read_file};

pub(crate) fn workspace_trust_roots(path: Option<&Path>) -> BTreeSet<PathBuf> {
    let Some(projects) = path
        .and_then(|path| read_file(path, None).ok())
        .and_then(|bytes| object(&bytes))
        .and_then(|mut config| config.remove("projects"))
    else {
        return BTreeSet::new();
    };
    projects
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(root, settings)| {
            let root = Path::new(root);
            (root.is_absolute() && settings["hasTrustDialogAccepted"] == true)
                .then(|| root.to_owned())
        })
        .collect()
}

pub(crate) fn workspace_trusted(cwd: &Path, config: Option<&Path>) -> bool {
    if is_home_workspace(cwd) {
        return false;
    }
    let worktree = local::repository_worktree(cwd);
    let roots = workspace_trust_roots(crate::mcp::global_config(config).as_deref());
    roots.contains(workspace_permission_scope(cwd).as_ref())
        || roots.iter().any(|root| {
            cwd.starts_with(root) && worktree.is_none_or(|worktree| root.starts_with(worktree))
        })
}

pub(crate) fn workspace_permission_scope(cwd: &Path) -> Cow<'_, Path> {
    local::repository_settings_root(cwd)
        .map(Cow::Owned)
        .unwrap_or_else(|| Cow::Borrowed(local::repository_worktree(cwd).unwrap_or(cwd)))
}

pub(crate) fn workspace_permissions_trusted(cwd: &Path, config: Option<&Path>) -> bool {
    !is_home_workspace(cwd)
        && workspace_trust_roots(crate::mcp::global_config(config).as_deref())
            .contains(workspace_permission_scope(cwd).as_ref())
}

pub(crate) fn workspace_permission_review(
    cwd: &Path,
    user: Option<&Path>,
    sources: InstructionSources,
    inherited_trust: bool,
) -> Vec<String> {
    let local = sources.local.then(|| LocalSettings::for_workspace(cwd));
    let mut grants = PermissionFiles::default();
    grants.set_workspace_trust(false, inherited_trust, user);
    let mut review = Vec::new();
    for layer in file_layers(cwd, user, sources, local.as_ref()) {
        let Some(root) = layer.root else { continue };
        if grants.grants_workspace_settings(root, &layer.path) {
            continue;
        }
        let Some(settings) = read_file(&layer.path, Some(root))
            .ok()
            .and_then(|bytes| object(&bytes))
        else {
            continue;
        };
        for (key, label) in [("allow", "Allow"), ("additionalDirectories", "Directory")] {
            for entry in workspace_permission_entries(&settings, key) {
                review.push(format!("{label} {entry:?} · {:?}", layer.path));
            }
        }
    }
    review
}

pub(super) fn workspace_permission_entries<'a>(
    settings: &'a Map<String, Value>,
    key: &str,
) -> impl Iterator<Item = &'a str> {
    settings
        .get("permissions")
        .and_then(|permissions| permissions.get(key))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

pub(crate) fn is_home_workspace(cwd: &Path) -> bool {
    std::env::home_dir()
        .and_then(|home| home.canonicalize().ok())
        .as_deref()
        == Some(cwd)
}

pub(crate) fn remember_workspace_trust(path: &Path, cwd: &Path) -> io::Result<()> {
    let cwd = cwd
        .to_str()
        .ok_or_else(|| io::Error::other("Workspace path must be UTF-8"))?;
    let root = path.parent().expect("global configuration directory");
    update_settings_file(root, ".claude.json", |object| {
        let projects = object
            .entry("projects")
            .or_insert_with(|| Value::Object(Map::new()));
        let projects = projects.as_object_mut().ok_or_else(|| {
            io::Error::other("Expected a projects object in the global configuration")
        })?;
        let entry = projects
            .entry(cwd)
            .or_insert_with(|| Value::Object(Map::new()));
        let entry = entry
            .as_object_mut()
            .ok_or_else(|| io::Error::other("Expected workspace trust settings to be an object"))?;
        entry.insert("hasTrustDialogAccepted".into(), Value::Bool(true));
        Ok(())
    })
}
