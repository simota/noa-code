use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use noa_code_core::Message;
use noa_code_tools::PermissionRules;
use serde_json::Value;

use super::{relative_eval_directory, subdirectory, transcript};

#[derive(Default)]
pub(super) struct Context {
    pub history: Vec<Message>,
    fixtures: Vec<PathBuf>,
    scaffold: Option<PathBuf>,
    dir: PathBuf,
}

impl Context {
    pub fn load(case: &Path, value: Option<Value>) -> Result<Self, String> {
        let mut context = Self {
            dir: case.into(),
            ..Self::default()
        };
        let Some(value) = value else {
            return Ok(context);
        };
        let fields = value.as_object().ok_or("context must be a mapping")?;
        for key in fields.keys() {
            if !matches!(
                key.as_str(),
                "history_file" | "add_dirs" | "scaffold_script"
            ) {
                return Err(format!("Unknown eval context field {key}"));
            }
        }
        if let Some(history) = fields.get("history_file") {
            let path = history.as_str().ok_or("history_file must be a path")?;
            context.history = transcript::history(transcript::read(case, path)?)?;
        }
        if let Some(script) = fields.get("scaffold_script") {
            context.scaffold = Some(relative_path(
                script.as_str().ok_or("scaffold_script must be a path")?,
            )?);
        }
        if let Some(dirs) = fields.get("add_dirs") {
            for directory in dirs.as_array().ok_or("add_dirs must be an array")? {
                let relative =
                    relative_path(directory.as_str().ok_or("Expected an add_dirs path")?)?;
                subdirectory(case, &relative, false)?;
                context.fixtures.push(relative);
            }
            context.fixtures.sort();
            context.fixtures.dedup();
        }
        Ok(context)
    }

    pub async fn scaffold(&self, root: &Path, home: &Path, temp: &Path) -> Result<(), String> {
        let Some(relative) = &self.scaffold else {
            return Ok(());
        };
        let parent = subdirectory(
            &self.dir,
            relative.parent().expect("scaffold path parent"),
            false,
        )?;
        let script = parent.join(relative.file_name().expect("scaffold script name"));
        let failure = |reason| format!("scaffold failed for {}: {reason}", relative.display());
        if !script
            .symlink_metadata()
            .map_err(|error| failure(error.to_string()))?
            .is_file()
        {
            return Err(failure("expected a regular script file".into()));
        }
        let mut command = tokio::process::Command::new("bash");
        command
            .args(["--noprofile", "--norc"])
            .arg(script)
            .current_dir(root)
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", temp)
            .env("TERM", "dumb")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true);
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        let mut child = command
            .spawn()
            .map_err(|error| failure(error.to_string()))?;
        let _group = noa_code_tools::ChildGroup::for_child(&child);
        let status = tokio::time::timeout(Duration::from_secs(120), child.wait())
            .await
            .map_err(|_| failure("timed out after 120s".into()))?
            .map_err(|error| failure(error.to_string()))?;
        if !status.success() {
            return Err(failure(status.to_string()));
        }
        Ok(())
    }

    pub fn stage(&self, root: &Path) -> Result<Vec<String>, String> {
        let mut granted: Vec<&Path> = Vec::new();
        let mut denied = Vec::new();
        let rules = PermissionRules::default();
        for path in &self.fixtures {
            if granted.iter().any(|parent| path.starts_with(parent)) {
                continue;
            }
            let source = subdirectory(&self.dir, path, false)?;
            let parent = subdirectory(root, path.parent().expect("fixture path parent"), true)?;
            let destination = parent.join(path.file_name().expect("fixture directory name"));
            copy_directory(&rules, &source, &source, &destination)?;
            let pattern = escape_rule_path(path.to_str().expect("configured UTF-8 path"));
            denied.push(format!("Edit(./{pattern}/**)"));
            granted.push(path);
        }
        Ok(denied)
    }

    pub fn input_paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.fixtures
            .iter()
            .chain(self.scaffold.iter())
            .map(|relative| self.dir.join(relative))
    }
}

pub(super) fn escape_rule_path(path: &str) -> String {
    let mut pattern = String::with_capacity(path.len());
    for ch in path.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[' | ']' | '{' | '}' | ' ') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern
}

pub(super) fn relative_path(value: &str) -> Result<PathBuf, String> {
    let invalid = || format!("Expected a path inside the eval case directory: {value:?}");
    if value.chars().any(char::is_control) {
        return Err(invalid());
    }
    relative_eval_directory(Path::new(value)).map_err(|_| invalid())
}

fn copy_directory(
    rules: &PermissionRules,
    approved: &Path,
    source: &Path,
    destination: &Path,
) -> Result<(), String> {
    let copy_error = |error| format!("Cannot copy fixture {}: {error}", source.display());
    fs::create_dir(destination).map_err(copy_error)?;
    for entry in fs::read_dir(source).map_err(copy_error)? {
        let entry = entry.map_err(copy_error)?;
        let kind = entry.file_type().map_err(copy_error)?;
        let target = destination.join(entry.file_name());
        if kind.is_dir() {
            copy_directory(rules, approved, &entry.path(), &target)?;
        } else if kind.is_file() {
            let (mut input, _) = rules
                .open_workspace_file(approved, &entry.path(), &[])
                .map_err(copy_error)?;
            let mut output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(target)
                .map_err(copy_error)?;
            std::io::copy(&mut input, &mut output).map_err(copy_error)?;
        } else {
            return Err(format!(
                "Expected a regular fixture file or directory: {}",
                entry.path().display()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::escape_rule_path;

    #[test]
    fn rule_paths_escape_every_pattern_character() {
        assert_eq!(escape_rule_path("/a {b}[c]*?"), "/a\\ \\{b\\}\\[c\\]\\*\\?");
    }
}
