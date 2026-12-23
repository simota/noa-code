use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::SystemTime;

use serde_json::{Map, Value};

use super::helper::{self, HelperConfig};

pub(super) const BEHAVIOR: &str = "managedSourcesBehavior";
pub(super) const WSL_INHERITS: &str = "wslInheritsWindowsSettings";
const MDM_PLIST: &str = "/Library/Managed Preferences/com.anthropic.claudecode.plist";
const WINDOWS_DIRECTORY: &str = "/mnt/c/Program Files/ClaudeCode";
const CROSS_SOURCE_LOCKS: [&str; 3] = [
    "allowManagedMcpServersOnly",
    "forceRemoteSettingsRefresh",
    "disableClaudeAiConnectors",
];

pub(super) type Source = Vec<Map<String, Value>>;

fn policy_key(key: &str, value: &Value) -> bool {
    key != BEHAVIOR && key != WSL_INHERITS && !value.is_null()
}

fn has_policy(source: &[Map<String, Value>]) -> bool {
    source
        .iter()
        .any(|layer| layer.iter().any(|(key, value)| policy_key(key, value)))
}

fn behavior(sources: &[Source]) -> Option<&str> {
    sources
        .iter()
        .find(|source| {
            has_policy(source)
                || source
                    .iter()
                    .any(|layer| layer.get(BEHAVIOR).is_some_and(|value| !value.is_null()))
        })?
        .iter()
        .rev()
        .find_map(|layer| layer.get(BEHAVIOR)?.as_str())
}

fn cross_source_layer(sources: &[Source]) -> Map<String, Value> {
    let mut cross = Map::new();
    let mut env = Map::new();
    let mut denied = Vec::new();
    for layer in sources.iter().rev().flat_map(|source| source.iter()) {
        for key in CROSS_SOURCE_LOCKS {
            if layer.get(key) == Some(&Value::Bool(true)) {
                cross.insert(key.into(), Value::Bool(true));
            }
        }
        if let Some(entries) = layer.get("deniedMcpServers").and_then(Value::as_array) {
            denied.extend(entries.iter().cloned());
        }
        if let Some(values) = layer.get("env").and_then(Value::as_object) {
            env.extend(values.clone());
        }
        match layer.get(super::super::attribution::KEY) {
            Some(Value::Bool(false)) => {
                cross.insert(super::super::attribution::KEY.into(), Value::Bool(false));
            }
            Some(Value::Object(values)) if values.get("commit") == Some(&Value::from("")) => {
                cross.insert(
                    super::super::attribution::KEY.into(),
                    serde_json::json!({"commit": ""}),
                );
            }
            _ => {}
        }
        if layer.get(super::super::attribution::LEGACY_KEY) == Some(&Value::Bool(false)) {
            cross.insert(
                super::super::attribution::LEGACY_KEY.into(),
                Value::Bool(false),
            );
        }
    }
    if !denied.is_empty() {
        cross.insert("deniedMcpServers".into(), Value::Array(denied));
    }
    if !env.is_empty() {
        cross.insert("env".into(), Value::Object(env));
    }
    cross
}

pub(super) fn combine(sources: Vec<Source>) -> io::Result<Source> {
    let selected = sources.iter().position(|source| has_policy(source));
    let Some(selected) = selected else {
        return Ok(sources.into_iter().rev().flatten().collect());
    };
    if let Some(config) = helper::configured(&sources[selected]) {
        let config = HelperConfig::parse(config)?;
        if let Some(settings) = helper::managed_settings(&config)? {
            return Ok(vec![settings]);
        }
    }
    if behavior(&sources) == Some("merge") {
        return Ok(sources.into_iter().rev().flatten().collect());
    }
    let others: Vec<Source> = sources
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != selected)
        .map(|(_, source)| source.clone())
        .collect();
    let cross = cross_source_layer(&others);
    let mut layers = Vec::new();
    if !cross.is_empty() {
        layers.push(cross);
    }
    layers.extend(sources.into_iter().nth(selected).unwrap_or_default());
    Ok(layers)
}

pub(super) fn wsl_chain(
    windows: Source,
    linux: impl FnOnce() -> io::Result<Source>,
) -> io::Result<Source> {
    let inherits = windows
        .iter()
        .rev()
        .find_map(|layer| layer.get(WSL_INHERITS)?.as_bool())
        == Some(true);
    if inherits && has_policy(&windows) {
        Ok(windows)
    } else {
        linux()
    }
}

pub(super) fn windows_directory(directory: &Path) -> Option<PathBuf> {
    let wsl = std::env::var_os("WSL_DISTRO_NAME").is_some()
        || std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .is_ok_and(|release| release.to_ascii_lowercase().contains("microsoft"));
    (cfg!(target_os = "linux") && wsl && directory == Path::new(super::DIRECTORY))
        .then(|| PathBuf::from(WINDOWS_DIRECTORY))
}

static MDM: Mutex<Option<(SystemTime, Map<String, Value>)>> = Mutex::new(None);

pub(super) fn mdm_source(directory: &Path) -> io::Result<Source> {
    if !cfg!(target_os = "macos") || directory != Path::new(super::DIRECTORY) {
        return Ok(Vec::new());
    }
    let modified = match std::fs::metadata(MDM_PLIST) {
        Ok(metadata) => metadata.modified()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut cached = MDM.lock().expect("MDM policy");
    if let Some((stamp, settings)) = cached.as_ref()
        && *stamp == modified
    {
        return Ok(vec![settings.clone()]);
    }
    let output = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-", MDM_PLIST])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{MDM_PLIST}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let settings: Map<String, Value> = serde_json::from_slice(&output.stdout)
        .map_err(|error| io::Error::other(format!("{MDM_PLIST}: {error}")))?;
    *cached = Some((modified, settings.clone()));
    Ok(vec![settings])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn source(values: &[Value]) -> Source {
        values
            .iter()
            .map(|value| value.as_object().unwrap().clone())
            .collect()
    }

    #[test]
    fn first_wins_uses_the_highest_source_with_a_policy_key_plus_cross_source_keys() {
        let mdm = source(&[json!({
            "model":"mdm-model",
            "permissions":{"deny":["Bash(mdm)"]},
            "env":{"SHARED":"mdm"}
        })]);
        let file = source(&[
            json!({
                "model":"file-model",
                "permissions":{"deny":["Bash(file)"]},
                "allowManagedMcpServersOnly":true,
                "deniedMcpServers":[{"serverName":"file-denied"}],
                "env":{"SHARED":"file","FILE_ONLY":"1"},
                "attribution":{"commit":"","pr":"kept out"}
            }),
            json!({"cleanupPeriodDays":7}),
        ]);
        let layers = combine(vec![mdm.clone(), file.clone()]).unwrap();
        assert_eq!(layers.len(), 2);
        let (cross, selected) = (&layers[0], &layers[1]);
        assert_eq!(selected, &mdm[0]);
        assert_eq!(cross["allowManagedMcpServersOnly"], true);
        assert_eq!(
            cross["deniedMcpServers"],
            json!([{"serverName":"file-denied"}])
        );
        assert_eq!(cross["env"], json!({"SHARED":"file","FILE_ONLY":"1"}));
        assert_eq!(cross["attribution"], json!({"commit":""}));
        assert!(cross.get("model").is_none() && cross.get("cleanupPeriodDays").is_none());
        let control_only = source(&[json!({"managedSourcesBehavior":"first-wins"})]);
        let layers = combine(vec![control_only, file.clone()]).unwrap();
        assert_eq!(layers.last().unwrap(), &file[1]);
        assert!(
            layers
                .iter()
                .all(|layer| layer.get("model") != Some(&json!("mdm-model")))
        );
    }

    #[test]
    fn merge_applies_every_admin_source_with_the_higher_one_last() {
        let mut mdm = json!({"model":"mdm-model","permissions":{"deny":["Bash(mdm)"]}});
        mdm["managedSourcesBehavior"] = json!("merge");
        let mdm = source(&[mdm]);
        let file = source(&[json!({"model":"file-model","permissions":{"deny":["Bash(file)"]}})]);
        let layers = combine(vec![mdm.clone(), file.clone()]).unwrap();
        assert_eq!(layers, [file[0].clone(), mdm[0].clone()]);
        let lower_opt_in =
            source(&[json!({"managedSourcesBehavior":"merge","model":"file-model"})]);
        let layers = combine(vec![source(&[json!({"model":"mdm-model"})]), lower_opt_in]).unwrap();
        assert_eq!(layers, source(&[json!({"model":"mdm-model"})]));
        let control_above = source(&[json!({"managedSourcesBehavior":"merge"})]);
        let layers = combine(vec![control_above, mdm.clone(), file.clone()]).unwrap();
        assert_eq!(layers.len(), 3);
    }

    #[test]
    fn wsl_reads_the_windows_policy_only_when_it_opts_in_and_carries_policy() {
        let linux = || Ok(source(&[json!({"model":"linux"})]));
        let windows = source(&[json!({"wslInheritsWindowsSettings":true,"model":"windows"})]);
        assert_eq!(wsl_chain(windows.clone(), linux).unwrap(), windows);
        let control_only = source(&[json!({"wslInheritsWindowsSettings":true})]);
        assert_eq!(wsl_chain(control_only, linux).unwrap(), linux().unwrap());
        let not_opted = source(&[json!({"model":"windows"})]);
        assert_eq!(wsl_chain(not_opted, linux).unwrap(), linux().unwrap());
        let opted_out = source(&[json!({"wslInheritsWindowsSettings":false,"model":"windows"})]);
        assert_eq!(wsl_chain(opted_out, linux).unwrap(), linux().unwrap());
    }
}
