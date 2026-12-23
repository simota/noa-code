use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_tools::{ContextFiles, PermissionRules};
use serde_json::Value;

use super::Stream;
use crate::print_output::register_repo_root_response;
use crate::settings::{DirectorySettings, DirectorySource};

pub(super) struct WorkspaceRegistration {
    pub(super) cwd: PathBuf,
    pub(super) launch_roots: Arc<[(PathBuf, PathBuf)]>,
    pub(super) context: ContextFiles,
    pub(super) directories: DirectorySettings,
    pub(super) rules: Arc<PermissionRules>,
}

impl WorkspaceRegistration {
    pub(super) fn register(&self, request: &Value) -> Result<(PathBuf, bool), String> {
        let target = request["directory"]
            .as_str()
            .filter(|target| !target.is_empty() && !target.chars().any(char::is_control))
            .ok_or("target path could not be resolved")?;
        let directory =
            PermissionRules::directory_target(&self.cwd, Path::new(target)).map_err(|error| {
                if error.kind() == io::ErrorKind::NotADirectory {
                    format!("{target} is not a directory")
                } else {
                    "target path could not be resolved".to_owned()
                }
            })?;
        if directory == self.cwd {
            return Err(format!(
                "{target} is the session's working directory, which is already registered; pass the cloned repo's own directory instead"
            ));
        }
        let within_primary = directory.starts_with(&self.cwd)
            && self.cwd.canonicalize().is_ok_and(|path| path == self.cwd);
        if !within_primary
            && !self.launch_roots.iter().any(|(requested, initial)| {
                directory.starts_with(initial)
                    && PermissionRules::directory_target(&self.cwd, requested)
                        .is_ok_and(|resolved| resolved == *initial)
                    && initial
                        .canonicalize()
                        .is_ok_and(|resolved| resolved == *initial)
            })
        {
            return Err(format!(
                "{target} is not a subdirectory of the session's working directory or of a launch-time --add-dir root that still leads where it first did"
            ));
        }
        let reload_plugins = match &request["reload_plugins"] {
            Value::Null => false,
            Value::Bool(reload) => *reload,
            Value::Number(number) => number.as_f64() != Some(0.0),
            Value::String(text) => !text.is_empty(),
            Value::Array(_) | Value::Object(_) => true,
        };
        let reload_skills = match request["reload_skills"].as_bool() {
            Some(reload) => reload,
            None if request["reload_skills"].is_null() => false,
            None => return Err("reload_skills must be a boolean".into()),
        };
        let updated = match request["reload_claude_md"] {
            Value::Null | Value::Bool(false) => None,
            Value::Bool(true) => {
                let mut roots = self.context.explicit_workspace_directories();
                if !roots.contains(&directory) {
                    roots.push(directory.clone());
                }
                self.directories.prepare_instruction_reload(&roots)?
            }
            _ => return Err("reload_claude_md must be a boolean".into()),
        };
        if !self
            .context
            .register_workspace_directory(&directory, reload_skills)
            .map_err(|error| error.to_string())?
        {
            return Err(format!(
                "{target} is already a registered working directory"
            ));
        }
        if let Some(updated) = updated {
            *self
                .directories
                .system_update
                .write()
                .expect("system prompt update") = updated;
        }
        self.directories
            .notify_added(&self.cwd, &directory, DirectorySource::RegisterRepoRoot);
        Ok((directory, reload_plugins))
    }
}

impl Stream {
    pub(crate) fn configure_repository_registration(
        &mut self,
        cwd: &Path,
        launch_roots: Vec<(PathBuf, PathBuf)>,
        context: &ContextFiles,
        directories: &DirectorySettings,
        rules: Arc<PermissionRules>,
    ) {
        self.workspace = Some(WorkspaceRegistration {
            cwd: cwd.to_owned(),
            launch_roots: launch_roots.into(),
            context: context.clone(),
            directories: directories.clone(),
            rules,
        });
    }

    pub(super) fn finish_repository_registration(
        &self,
        writer: &mut impl Write,
        id: &str,
        directory: PathBuf,
    ) -> io::Result<()> {
        register_repo_root_response(writer, id, Ok(directory.clone()))?;
        let workspace = self
            .workspace
            .as_ref()
            .expect("registered repository workspace");
        if !workspace.directories.hooks_disabled() {
            self.hooks.repo_root_registered(
                &self.mcp_host,
                workspace.directories.start_input(&workspace.cwd),
                &directory,
            );
        }
        Ok(())
    }
}
