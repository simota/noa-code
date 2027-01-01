use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use crate::plugins::component;

use super::super::cases;
use super::super::{PLUGIN, ROOT_MANIFEST, eval_directory};

#[derive(Clone)]
pub(super) struct EvalInputs<'a> {
    pub(super) directories: [Option<&'a Path>; 2],
    pub(super) files: Vec<PathBuf>,
}

impl EvalInputs<'_> {
    pub(super) fn overlaps_plugin(&self, path: &Path, case: &Path) -> bool {
        self.files.iter().any(|input| path.starts_with(input))
            || self.directories.iter().flatten().any(|directory| {
                path.starts_with(directory)
                    && (case.starts_with(path) || cases::eval_material(path, directory))
            })
    }

    fn excludes(&self, path: &Path, plugin: &Path) -> bool {
        self.files.iter().any(|input| path.starts_with(input))
            || self.directories.iter().flatten().any(|directory| {
                path.starts_with(directory)
                    && (directory.starts_with(plugin)
                        || path
                            .ancestors()
                            .take_while(|parent| *parent != plugin)
                            .any(|parent| cases::eval_material(parent, directory)))
            })
    }
}

pub(super) fn stage_plugin(
    root: &Path,
    inputs: &EvalInputs<'_>,
    snapshot: &Path,
    document: Option<&Value>,
    read_mcp: bool,
) -> Result<Plugin, String> {
    let mut clean = serde_json::Map::new();
    let mut paths = vec![
        PathBuf::from("SKILL.md"),
        PathBuf::from("skills"),
        PathBuf::from("commands"),
        PathBuf::from("agents"),
    ];
    if let Some(document) = document {
        let name = document["name"]
            .as_str()
            .filter(|name| component(name))
            .ok_or("The plugin manifest requires a valid name")?;
        clean.insert("name".into(), json!(name));
        for field in ["description", "version"] {
            if let Some(value) = document.get(field) {
                clean.insert(field.into(), value.clone());
            }
        }
        let excluded = |path: &str| {
            let source = root.join(path);
            inputs.excludes(&source, root)
                || source
                    .canonicalize()
                    .is_ok_and(|path| inputs.excludes(&path, root))
        };
        for field in ["skills", "commands", "agents"] {
            if let Some(mut value) = document.get(field).cloned() {
                match &mut value {
                    Value::String(path) if excluded(path) => value = json!([]),
                    Value::String(path) => paths.push(PathBuf::from(path.as_str())),
                    Value::Array(values) => {
                        values.retain(|value| value.as_str().is_none_or(|path| !excluded(path)));
                        paths.extend(values.iter().filter_map(Value::as_str).map(PathBuf::from));
                    }
                    Value::Object(commands) if field == "commands" => {
                        commands.retain(|_, command| {
                            command["source"]
                                .as_str()
                                .is_none_or(|path| !excluded(path))
                        });
                        paths.extend(
                            commands
                                .values()
                                .filter_map(|command| command["source"].as_str())
                                .map(PathBuf::from),
                        );
                    }
                    _ => {}
                }
                clean.insert(field.into(), value);
            }
        }
    } else {
        let name = root
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| component(name))
            .unwrap_or("eval-skill");
        clean.insert("name".into(), json!(name));
    }
    let plugin = snapshot.join("plugin");
    let manifest = plugin.join(PLUGIN);
    fs::create_dir_all(manifest.parent().expect("manifest directory"))
        .map_err(|error| error.to_string())?;
    fs::write(
        &manifest,
        serde_json::to_vec(&clean).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    paths.sort();
    paths.dedup();
    let mut total = 0;
    let root_skill = root
        .join("SKILL.md")
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
        && match clean.get("skills") {
            None => !root.join("skills").is_dir(),
            Some(Value::Array(paths)) => paths.iter().any(explicit_root_skill),
            Some(path) => explicit_root_skill(path),
        };
    if root_skill {
        stage_root_skill_assets(root, inputs, &plugin, &mut total)?;
    }
    for path in paths {
        if path
            .components()
            .any(|part| !matches!(part, Component::CurDir | Component::Normal(_)))
        {
            return Err("Eval plugin components must stay within the plugin directory".into());
        }
        let explicit_root = path.components().all(|part| part == Component::CurDir);
        let source = root.join(&path);
        if explicit_root {
            for child in cases::children(root)? {
                if child
                    .join("SKILL.md")
                    .symlink_metadata()
                    .is_ok_and(|file| file.is_file())
                {
                    snapshot_component(root, &child, inputs, &plugin, &mut total, false)?;
                }
            }
        } else {
            snapshot_component(root, &source, inputs, &plugin, &mut total, false)?;
        }
    }
    let declared = if read_mcp {
        noa_code_tools::LocalPlugin::declared_mcp_servers(
            root,
            &noa_code_tools::PermissionRules::default(),
        )
        .map_err(|error| {
            format!(
                "Cannot read MCP declarations for {}: {error}",
                root.display()
            )
        })?
    } else {
        Vec::new()
    };
    let name = clean["name"].as_str().expect("plugin name");
    Ok(Plugin {
        path: plugin,
        name: name.to_owned(),
        root_skill_directory: root_skill.then(|| {
            root.file_name()
                .and_then(|name| name.to_str())
                .filter(|name| component(name))
                .unwrap_or(name)
                .to_owned()
        }),
        declared,
    })
}

fn explicit_root_skill(path: &Value) -> bool {
    path.as_str().is_some_and(|path| {
        !path.is_empty()
            && Path::new(path)
                .components()
                .all(|part| part == Component::CurDir)
    })
}

fn stage_root_skill_assets(
    root: &Path,
    inputs: &EvalInputs<'_>,
    snapshot: &Path,
    total: &mut usize,
) -> Result<(), String> {
    let mut inputs = inputs.clone();
    inputs.files.extend([
        root.join("evals"),
        root.join(eval_directory(Some(root), None)?),
    ]);
    for source in cases::children(root)? {
        let name = source.file_name().and_then(|name| name.to_str());
        if name.is_some_and(|name| cases::case_entries().any(|entry| entry == name))
            || matches!(
                name,
                Some(
                    ROOT_MANIFEST
                        | "settings.json"
                        | "settings.local.json"
                        | "skills"
                        | "agents"
                        | "commands"
                        | "hooks"
                        | "bin"
                        | "monitors"
                        | "output-styles"
                        | "themes"
                        | "workflows"
                )
            )
        {
            continue;
        }
        snapshot_component(root, &source, &inputs, snapshot, total, true)?;
    }
    Ok(())
}

fn snapshot_component(
    root: &Path,
    source: &Path,
    inputs: &EvalInputs<'_>,
    destination: &Path,
    total: &mut usize,
    include_assets: bool,
) -> Result<(), String> {
    if inputs.excludes(source, root)
        || source
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with('.'))
    {
        return Ok(());
    }
    let meta = match source.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    if !(meta.is_dir()
        || meta.is_file() && (include_assets || source.extension().is_some_and(|ext| ext == "md")))
    {
        return Ok(());
    }
    let absolute = source.canonicalize().map_err(|error| error.to_string())?;
    if !absolute.starts_with(root) || inputs.excludes(&absolute, root) {
        return Ok(());
    }
    let output = destination.join(absolute.strip_prefix(root).expect("in-tree path"));
    if meta.is_dir() {
        let include_assets = include_assets
            || absolute
                .join("SKILL.md")
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_file());
        fs::create_dir_all(output).map_err(|error| error.to_string())?;
        for child in cases::children(source)? {
            snapshot_component(root, &child, inputs, destination, total, include_assets)?;
        }
    } else if !output.is_file() {
        let data =
            crate::settings::read_file(&absolute, Some(root)).map_err(|error| error.to_string())?;
        *total += data.len();
        if *total > 16 * 1024 * 1024 {
            return Err("Eval plugin snapshot exceeds 16 MiB".into());
        }
        fs::create_dir_all(output.parent().expect("plugin file directory"))
            .map_err(|error| error.to_string())?;
        fs::write(output, data).map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub(super) struct Plugin {
    pub(super) path: PathBuf,
    pub(super) name: String,
    pub(super) root_skill_directory: Option<String>,
    pub(super) declared: Vec<String>,
}
