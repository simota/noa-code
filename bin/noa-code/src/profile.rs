use std::collections::BTreeMap;
use std::path::Path;

use noa_code_tools::{ProtectedPaths, VerificationPlan};
use serde_json::Value;

pub fn personal_verification(cwd: &Path) -> Result<Option<VerificationPlan>, String> {
    let Some(directory) = crate::private_config::directory() else {
        return Ok(None);
    };
    let file = directory.join("verification.json");
    let Some(contents) = crate::private_config::read(&file)
        .map_err(|error| format!("cannot read noa-code/verification.json: {error}"))?
    else {
        return Ok(None);
    };
    let cwd = cwd
        .canonicalize()
        .map_err(|_| "cannot resolve verification directory")?;
    let commands: BTreeMap<String, String> = serde_json::from_str(&contents)
        .map_err(|_| "invalid noa-code/verification.json: expected a JSON object mapping absolute paths to commands")?;
    for (path, command) in &commands {
        if !Path::new(path).is_absolute()
            || path.contains('\0')
            || command.trim().is_empty()
            || command.contains('\0')
        {
            return Err(
                "invalid noa-code/verification.json: use absolute paths and nonempty commands"
                    .into(),
            );
        }
    }
    let Some(command) = cwd.to_str().and_then(|path| commands.get(path)) else {
        return Ok(None);
    };
    let root = crate::settings::repository_worktree(&cwd).unwrap_or(&cwd);
    if file
        .canonicalize()
        .map_err(|_| "cannot resolve verification.json")?
        .starts_with(root)
    {
        return Err("keep noa-code/verification.json outside the workspace".into());
    }
    Ok(Some(VerificationPlan {
        full: command.clone(),
        command: command.clone(),
        environment: Vec::new(),
        needs_unsandboxed: Vec::new(),
    }))
}

pub struct Profile {
    pub verify: VerificationPlan,
    pub protected: ProtectedPaths,
    pub patterns: Vec<String>,
    pub always: Vec<String>,
    pub available: Vec<String>,
    pub skills_dir: String,
}

impl Profile {
    pub fn detect(cwd: &Path) -> Result<Option<Self>, String> {
        noa_code_noa::project_profile(cwd)
            .map(|source| Self::parse(cwd, source))
            .transpose()
    }

    fn parse(cwd: &Path, source: &str) -> Result<Self, String> {
        let mut section = "";
        let mut fields = BTreeMap::new();
        for (index, line) in source.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line
                .strip_prefix('[')
                .and_then(|tail| tail.strip_suffix(']'))
            {
                section = name;
                continue;
            }
            let invalid = || format!("invalid bundled Noa profile on line {}", index + 1);
            let (key, value) = line.split_once('=').ok_or_else(invalid)?;
            let value: Value = serde_json::from_str(value.trim()).map_err(|_| invalid())?;
            if fields
                .insert(format!("{section}.{}", key.trim()), value)
                .is_some()
            {
                return Err(invalid());
            }
        }
        let string = |key: &str| {
            fields
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("invalid bundled Noa profile field {key}"))
        };
        let list = |key: &str| {
            fields
                .get(key)
                .and_then(Value::as_array)
                .and_then(|items| {
                    items
                        .iter()
                        .map(|value| value.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(|| format!("invalid bundled Noa profile field {key}"))
        };
        let mut environment = Vec::new();
        for key in fields.keys() {
            if let Some(name) = key.strip_prefix("verify.env.") {
                environment.push((name.to_owned(), string(key)?));
            }
        }
        let always = list("context.always")?;
        let mut available = list("context.on_demand")?;
        available.extend(always.iter().cloned());
        Ok(Self {
            verify: VerificationPlan {
                command: string("verify.command")?,
                full: string("verify.full")?,
                environment,
                needs_unsandboxed: list("verify.needs_unsandboxed")?,
            },
            protected: ProtectedPaths::new(cwd, &list("guard.paths")?),
            patterns: list("guard.deny_patterns")?,
            always,
            available,
            skills_dir: string("context.skills_dir")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activates_only_for_noa_layout_and_reads_bundled_commands() {
        let dir = noa_code_noa::WorkerFiles::prepare("").unwrap();
        let task = dir.task();
        let dir = task.parent().unwrap();
        assert!(Profile::detect(dir).unwrap().is_none());
        std::fs::create_dir_all(dir.join("crates/noa-vt")).unwrap();
        std::fs::create_dir(dir.join("scripts")).unwrap();
        std::fs::write(dir.join("scripts/verify.sh"), "").unwrap();
        let profile = Profile::detect(dir).unwrap().unwrap();
        assert_eq!(profile.verify.command, "scripts/verify.sh");
        assert_eq!(profile.verify.full, "scripts/verify.sh --full");
        assert_eq!(
            profile.verify.environment,
            [("CARGO_NET_OFFLINE".into(), "true".into())]
        );
        assert_eq!(profile.always, ["AGENTS.md", "CLAUDE.md"]);
        assert_eq!(profile.patterns, [r"#\[ignore\]", r"#\[allow\("]);
    }
}
