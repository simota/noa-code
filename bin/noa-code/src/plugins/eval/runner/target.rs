use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::plugins::{Store, component, details};

use super::super::cases::{DirectCase, EnclosingPlugin};
use super::super::eval_plugin_marker;

pub(super) struct Location {
    pub(super) root: PathBuf,
    pub(super) plugin_id: Option<String>,
    pub(super) case: Option<DirectCase>,
}

pub(super) fn target_directory(
    cwd: &Path,
    target: Option<&Path>,
    managed_dir: &Path,
) -> Result<Location, String> {
    let component = component;
    let name = target.and_then(Path::to_str).filter(|name| {
        name.split_once('@').map_or_else(
            || component(name),
            |(plugin, origin)| component(plugin) && component(origin),
        )
    });
    if let Some(name) = name
        && let Some(source) = named_target(cwd, name, managed_dir)?
    {
        return Ok(Location {
            root: source.plugin.root().to_owned(),
            plugin_id: Some(source.id),
            case: None,
        });
    }
    let path = cwd.join(target.unwrap_or(Path::new(".")));
    match path.canonicalize() {
        Ok(root) if root.is_dir() => Ok(Location {
            root,
            plugin_id: None,
            case: None,
        }),
        Ok(file)
            if matches!(
                file.file_name().and_then(|name| name.to_str()),
                Some("prompt.md" | "case.yaml")
            ) =>
        {
            let case = file.parent().expect("absolute case path");
            let closest = case.ancestors().find_map(|parent| {
                eval_plugin_marker(parent, parent != case).map(|marker| (parent, marker))
            });
            let (root, enclosing) = match closest {
                Some((root, marker)) => match check_implicit_plugin(root, &marker) {
                    Ok(()) => (root, EnclosingPlugin::Resolved),
                    Err(error) => {
                        let message = format!(
                            "Cannot load the enclosing plugin at {}: {error}",
                            root.display()
                        );
                        if root == case {
                            (case, EnclosingPlugin::Refused(message))
                        } else {
                            eprintln!("{}", crate::tui::safe_text(&message));
                            (case, EnclosingPlugin::Absent)
                        }
                    }
                },
                None => (case, EnclosingPlugin::Absent),
            };
            Ok(Location {
                root: root.to_owned(),
                plugin_id: None,
                case: Some(DirectCase {
                    directory: case.to_owned(),
                    enclosing,
                }),
            })
        }
        Ok(_) => Err("The eval target must be a plugin directory, prompt.md or case.yaml".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(name.map_or_else(
            || format!("Eval target {} was not found", path.display()),
            |name| format!("Plugin {name:?} was not found"),
        )),
        Err(error) => Err(format!("Cannot open eval target: {error}")),
    }
}

fn named_target(
    cwd: &Path,
    name: &str,
    managed_dir: &Path,
) -> Result<Option<details::Source>, String> {
    let sources = noa_code_agent::InstructionSources::ALL;
    let config = crate::claude_config_dir();
    let settings = crate::settings::Settings::load_with_managed(
        cwd,
        config.as_deref(),
        sources,
        None,
        managed_dir,
    )?;
    let store = Store::new(cwd, config.as_deref(), sources, &settings.permissions)
        .with_managed(&settings.managed_plugins);
    details::resolve(
        name,
        store,
        config.as_deref(),
        &[],
        &settings.permissions,
        crate::settings::workspace_trusted(cwd, config.as_deref()),
        settings.managed_plugins.allows_skills_directory(),
    )
    .map_err(|error| format!("Plugin {name:?} cannot be evaluated where sessions load it: {error}"))
}

fn check_implicit_plugin(root: &Path, marker: &Path) -> Result<(), String> {
    for path in std::iter::once(root).chain(marker.ancestors().take_while(|path| *path != root)) {
        let metadata = path
            .symlink_metadata()
            .map_err(|error| format!("Cannot inspect {}: {error}", path.display()))?;
        let reason = if metadata.is_symlink() {
            "is a symlink"
        } else if metadata.permissions().mode() & 0o002 != 0 {
            "is writable by other users"
        } else if metadata.permissions().mode() & 0o020 != 0 {
            "is group-writable"
        } else {
            continue;
        };
        return Err(format!("{} {reason}", path.display()));
    }
    Ok(())
}
