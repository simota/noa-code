use std::io;
use std::path::Path;

use serde_json::{Map, Value};

use crate::settings::local::LocalSettings;

use super::operations::{append, array};

pub(super) fn key(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other("permission settings path is not UTF-8"))
}

pub(super) fn lookup(state: &Map<String, Value>, path: &Path) -> io::Result<Map<String, Value>> {
    Ok(state
        .get(key(path)?)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default())
}

pub(super) fn approved_values(
    mut approved: Map<String, Value>,
    local: Option<&LocalSettings>,
    settings: &Map<String, Value>,
) -> io::Result<Map<String, Value>> {
    if let Some(local) = local {
        let directories = local.approved_directories(settings)?;
        if !directories.is_empty() {
            append(array(&mut approved, "additionalDirectories")?, directories);
        }
    }
    Ok(approved)
}
