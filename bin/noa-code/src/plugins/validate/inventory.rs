use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;

use noa_code_tools::{frontmatter, plugin_monitors, scalar_field};
use serde_json::{Map, Value, json};

use super::{Reader, child_type, manifest};
use crate::settings;

pub(super) fn collect(
    reader: Reader<'_>,
    root: &Path,
    document: &Value,
    inventory: &mut Value,
) -> io::Result<bool> {
    let fields = document.as_object().expect("validated plugin manifest");
    let Some(monitors) = monitor_entries(reader, root, fields)? else {
        return Ok(false);
    };
    inventory["monitors"] = json!(
        monitors
            .into_iter()
            .map(|monitor| { json!({"name":monitor.name,"command":monitor.command}) })
            .collect::<Vec<_>>()
    );
    let plugin = fields["name"].as_str().expect("validated plugin name");
    let resolved = root.canonicalize()?;
    for (kind, configured, default, key) in [
        (
            Kind::OutputStyle,
            fields.get("outputStyles"),
            "output-styles",
            "outputStyles",
        ),
        (
            Kind::Theme,
            manifest::theme_paths(fields).map(|(_, paths)| paths),
            "themes",
            "themes",
        ),
    ] {
        let paths = configured.map_or_else(
            || vec![(0, default)],
            |value| manifest::path_values(Some(value)),
        );
        let mut names = BTreeSet::new();
        for (_, path) in paths {
            kind.collect_names(
                reader,
                &root.join(path),
                &resolved,
                configured.is_some(),
                &mut names,
            )?;
        }
        inventory[key] = json!(
            names
                .into_iter()
                .map(|name| format!("{plugin}:{name}"))
                .collect::<Vec<_>>()
        );
    }
    if child_type(root, Path::new("bin"))?.is_some_and(|kind| kind.is_dir()) {
        let mut names = BTreeSet::new();
        for entry in reader.entries(&root.join("bin"))? {
            if !entry.file_type()?.is_dir() {
                names.insert(entry.file_name().to_string_lossy().into_owned());
            }
        }
        inventory["bin"] = json!(names);
    }
    Ok(true)
}

fn monitor_entries(
    reader: Reader<'_>,
    root: &Path,
    fields: &Map<String, Value>,
) -> io::Result<Option<Vec<plugin_monitors::Definition>>> {
    let declaration = plugin_monitors::declarations(fields)
        .last()
        .map(|(_, value)| value);
    if let Some(value) = declaration.filter(|value| value.is_array()) {
        return Ok(plugin_monitors::parse(value).ok());
    }
    let path = Path::new(
        declaration
            .and_then(Value::as_str)
            .unwrap_or(plugin_monitors::DEFAULT_FILE),
    );
    let Some(kind) = child_type(root, path)? else {
        return Ok(declaration.is_none().then(Vec::new));
    };
    if !kind.is_file() {
        return Ok(None);
    }
    let path = root.join(path);
    reader.check(&path)?;
    let resolved = root.canonicalize()?;
    let Some(value) = settings::read_file(&path, Some(&resolved))
        .ok()
        .and_then(|contents| serde_json::from_slice(&contents).ok())
    else {
        return Ok(None);
    };
    Ok(plugin_monitors::parse(&value).ok())
}

#[derive(Clone, Copy)]
enum Kind {
    OutputStyle,
    Theme,
}

impl Kind {
    fn collect_names(
        self,
        reader: Reader<'_>,
        source: &Path,
        root: &Path,
        file_override: bool,
        names: &mut BTreeSet<String>,
    ) -> io::Result<()> {
        let mut paths = vec![(source.to_owned(), true)];
        let mut directories = BTreeSet::new();
        while let Some((path, explicit)) = paths.pop() {
            let Some(actual) = path
                .canonicalize()
                .ok()
                .filter(|path| path.starts_with(root))
            else {
                continue;
            };
            let file_type = fs::metadata(&actual)?.file_type();
            if file_type.is_dir() {
                if (explicit || matches!(self, Self::OutputStyle))
                    && directories.insert(actual.clone())
                {
                    reader.check(&path)?;
                    paths.extend(
                        reader
                            .entries(&actual)?
                            .into_iter()
                            .map(|entry| (entry.path(), false)),
                    );
                }
            } else if file_type.is_file()
                && (!explicit || file_override)
                && self.accepts(&path, explicit)
            {
                reader.check(&path)?;
                reader.check(&actual)?;
                if let Some(name) = self.name(&path, &actual, root) {
                    names.insert(name);
                }
            }
        }
        Ok(())
    }

    fn accepts(self, path: &Path, explicit: bool) -> bool {
        match self {
            Self::OutputStyle => path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().to_ascii_lowercase().ends_with(".md")),
            Self::Theme => explicit || path.extension().is_some_and(|suffix| suffix == "json"),
        }
    }

    fn name(self, path: &Path, actual: &Path, root: &Path) -> Option<String> {
        let filename = path.file_name()?.to_str()?;
        let bytes = settings::read_file(actual, Some(root)).ok()?;
        match self {
            Self::OutputStyle => {
                let fallback = filename
                    .strip_suffix(".md")
                    .filter(|name| !name.is_empty())
                    .unwrap_or(filename);
                let text = std::str::from_utf8(&bytes).ok()?;
                Some(
                    frontmatter(text)
                        .and_then(|(header, _)| scalar_field(header, "name"))
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| fallback.to_owned()),
                )
            }
            Self::Theme => {
                serde_json::from_slice::<Map<String, Value>>(&bytes).ok()?;
                Some(
                    filename
                        .strip_suffix(".json")
                        .unwrap_or(filename)
                        .to_owned(),
                )
            }
        }
    }
}
