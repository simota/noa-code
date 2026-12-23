use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use noa_code_tools::{PermissionRules, ReadState};
use serde_json::{Value, json};

const DEFAULT_BYTES: usize = 1_000_000;
const MAX_BYTES: usize = 10_000_000;

pub fn seed(
    state: &ReadState,
    generation: u64,
    cwd: &Path,
    rules: &PermissionRules,
    launch_roots: &[(PathBuf, PathBuf)],
    request: &Value,
) {
    let (Some(path), Some(mtime)) = (request["path"].as_str(), request["mtime"].as_i64()) else {
        return;
    };
    if path.is_empty() {
        return;
    }
    if let Ok((file, requested)) = rules.open_workspace_file(cwd, Path::new(path), launch_roots)
        && let Ok(actual) = requested.canonicalize()
        && let Ok(opened) = file.metadata()
        && let Ok(current) = std::fs::symlink_metadata(&actual)
        && (opened.dev(), opened.ino()) == (current.dev(), current.ino())
    {
        state.seed(generation, actual, &opened, mtime);
    }
}

pub fn allows_implicit_read(model: &str) -> bool {
    let Some(model) = model.strip_prefix("claude-") else {
        return true;
    };
    let mut version = model.split(['-', '[']);
    let Some(family) = version.next() else {
        return false;
    };
    let Some(major) = version.next().and_then(|value| value.parse::<u8>().ok()) else {
        return false;
    };
    let minimum = if family == "opus" { 7 } else { 6 };
    major > 4
        || major == 4
            && version
                .next()
                .and_then(|value| value.parse::<u8>().ok())
                .is_some_and(|minor| minor >= minimum)
}

pub fn read(
    cwd: &Path,
    rules: &PermissionRules,
    launch_roots: &[(PathBuf, PathBuf)],
    request: &Value,
) -> Result<Value, String> {
    let raw = request["path"].as_str().unwrap_or_default();
    read_contents(cwd, rules, launch_roots, raw, request).ok_or_else(|| {
        let safe: String = raw.chars().filter(|ch| !ch.is_control()).collect();
        format!("read denied: {safe}")
    })
}

fn read_contents(
    cwd: &Path,
    rules: &PermissionRules,
    launch_roots: &[(PathBuf, PathBuf)],
    raw: &str,
    request: &Value,
) -> Option<Value> {
    let path = raw.trim();
    if path.is_empty() {
        return None;
    }
    let (file, abs_path) = rules
        .open_workspace_file(cwd, Path::new(path), launch_roots)
        .ok()?;
    let limit = number(&request["max_bytes"])
        .filter(|&value| value > 0.0)
        .map_or(DEFAULT_BYTES, |value| value.min(MAX_BYTES as f64) as usize);
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    let mut report = if request["encoding"] == "base64" {
        json!({"contents":noa_code_core::encode_base64(&bytes),"encoding":"base64"})
    } else {
        let text = String::from_utf8_lossy(&bytes);
        json!({"contents":text,"lossy":matches!(text, std::borrow::Cow::Owned(_))})
    };
    if truncated {
        report["truncated"] = json!(true);
    }
    report["absPath"] = json!(abs_path.to_string_lossy());
    report["requested_path"] = json!(raw);
    Some(report)
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(true) => Some(1.0),
        Value::String(value) => {
            let value = value.trim();
            for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
                if value
                    .get(..2)
                    .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
                {
                    return u64::from_str_radix(&value[2..], radix)
                        .ok()
                        .map(|digits| digits as f64);
                }
            }
            value.parse().ok()
        }
        Value::Array(values) if values.len() == 1 && !values[0].is_boolean() => number(&values[0]),
        _ => value.as_f64(),
    }
}
