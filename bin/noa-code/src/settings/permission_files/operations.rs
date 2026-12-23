use std::io;
use std::path::Path;

use noa_code_tools::{ClaudePermissionMode, PermissionOperation, PermissionRules};
use serde_json::{Map, Value, json};

use super::ledger::key;

pub(super) fn update_layer(
    cwd: &Path,
    anchor: &Path,
    settings: &mut Map<String, Value>,
    approved: &mut Map<String, Value>,
    operations: &[&PermissionOperation],
) -> io::Result<()> {
    let permissions = settings
        .entry("permissions")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| io::Error::other("expected a permissions object"))?;
    for operation in operations {
        update(cwd, anchor, permissions, approved, operation)?;
    }
    Ok(())
}

pub(super) fn array<'a>(
    object: &'a mut Map<String, Value>,
    kind: &str,
) -> io::Result<&'a mut Vec<Value>> {
    object
        .entry(kind)
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| io::Error::other(format!("expected an array for permissions.{kind}")))
}

pub(super) fn append(list: &mut Vec<Value>, values: Vec<Value>) {
    for value in values {
        if !list.contains(&value) {
            list.push(value);
        }
    }
}

fn update(
    cwd: &Path,
    settings_root: &Path,
    permissions: &mut Map<String, Value>,
    approved: &mut Map<String, Value>,
    operation: &PermissionOperation,
) -> io::Result<()> {
    use PermissionOperation::*;
    match operation {
        AddRules { behavior, rules }
        | ReplaceRules { behavior, rules }
        | RemoveRules { behavior, rules } => {
            let name = behavior.name();
            let mut values = Vec::new();
            for rule in rules {
                let value = Value::String(rule.text().map_err(io::Error::other)?);
                if !values.contains(&value) {
                    values.push(value);
                }
            }
            let changes = |list: &mut Vec<Value>| match operation {
                AddRules { .. } => append(list, values.clone()),
                ReplaceRules { .. } => *list = values.clone(),
                _ => list.retain(|rule| !values.contains(rule)),
            };
            changes(array(permissions, name)?);
            if name == "allow" {
                changes(array(approved, name)?);
            }
        }
        SetMode { mode } => {
            let mode: ClaudePermissionMode = mode.parse().map_err(io::Error::other)?;
            if mode != ClaudePermissionMode::BypassPermissions {
                permissions.insert("defaultMode".into(), json!(mode.name()));
                approved.insert("defaultMode".into(), json!(mode.name()));
            }
        }
        AddDirectories { directories } => {
            let mut values = Vec::new();
            for path in directories {
                let directory = PermissionRules::directory_target(cwd, path)?;
                values.push(json!(key(&directory)?));
            }
            append(array(permissions, "additionalDirectories")?, values.clone());
            append(array(approved, "additionalDirectories")?, values);
        }
        RemoveDirectories { directories } => {
            let directories = directories
                .iter()
                .map(|path| {
                    PermissionRules::directory_target(cwd, path).unwrap_or_else(|_| cwd.join(path))
                })
                .collect::<Vec<_>>();
            for target in [permissions, approved] {
                array(target, "additionalDirectories")?.retain(|value| {
                    value.as_str().is_none_or(|path| {
                        let resolved =
                            PermissionRules::directory_target(settings_root, Path::new(path))
                                .unwrap_or_else(|_| settings_root.join(path));
                        !directories.contains(&resolved)
                    })
                });
            }
        }
    }
    Ok(())
}
