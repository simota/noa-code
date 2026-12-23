use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::Path;
use std::{fs, io};

use serde_json::{Map, Value};

use crate::tui;

use super::MAX_BYTES;

pub(crate) fn inline_override(value: &OsStr) -> Option<&str> {
    value
        .to_str()
        .map(str::trim)
        .filter(|text| text.starts_with(['{', '[']))
}

pub fn read_override(value: &OsStr) -> Result<(OsString, Map<String, Value>), String> {
    if let Some(json) = inline_override(value) {
        let layer = object(json.as_bytes())
            .ok_or_else(|| "Invalid JSON provided to --settings".to_owned())?;
        Ok((value.to_owned(), layer))
    } else {
        let path = std::path::absolute(value)
            .map_err(|error| format!("cannot resolve --settings path: {error}"))?;
        let label = tui::safe_text(&path.to_string_lossy());
        let file = read_file(&path, None)
            .map_err(|error| format!("cannot read --settings file {label}: {error}"))?;
        let layer = object(&file).ok_or_else(|| format!("Invalid settings JSON in {label}"))?;
        Ok((path.into_os_string(), layer))
    }
}

pub(crate) fn read_file(path: &Path, root: Option<&Path>) -> io::Result<Vec<u8>> {
    let path = path.canonicalize()?;
    if root.is_some_and(|root| !path.starts_with(root)) {
        return Err(io::Error::other(
            "expected a file inside the working directory",
        ));
    }
    let metadata = fs::metadata(&path)?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES as u64 {
        return Err(io::Error::other(
            "expected a regular file no larger than 2 MiB",
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::other("settings exceed 2 MiB"));
    }
    Ok(bytes)
}

pub(super) fn object(bytes: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice::<Value>(bytes).ok()? {
        Value::Object(entries) => Some(entries),
        _ => None,
    }
}
