use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_core::{Tool, ToolContext};
use reqwest::Url;
use serde_json::Value;

use super::{Config, LanguageTool, Server};
use crate::settings::repository_worktree;

const DOCUMENT_LIMIT: u64 = 2 * 1024 * 1024;

pub(super) struct Source {
    pub(super) project: PathBuf,
    pub(super) folder: PathBuf,
    pub(super) uri: Url,
    pub(super) language: String,
    pub(super) text: String,
    pub(super) config: Config,
}

impl LanguageTool {
    pub(super) fn source(
        &self,
        path: &Path,
        cx: &ToolContext,
        diagnostics: bool,
    ) -> Result<(Arc<Server>, Source), String> {
        let (server, language) = self
            .servers
            .route(path)
            .ok_or("no enabled language server handles this file")?;
        if diagnostics && server.config.diagnostics == Some(false) {
            return Err("language server diagnostics are disabled".into());
        }
        let project = self
            .worktree
            .as_deref()
            .unwrap_or_else(|| repository_worktree(&cx.cwd).unwrap_or(&cx.cwd));
        let (file, requested) = self
            .open_source(path, cx)
            .map_err(|error| format!("cannot open the source file: {error}"))?;
        let config = server.config.for_project(&server.plugin, project)?;
        let folder = config
            .workspace_folder
            .as_deref()
            .map_or_else(|| project.to_owned(), |path| project.join(path));
        let folder = folder
            .canonicalize()
            .map_err(|_| "cannot open the language server workspace")?;
        if !folder.is_dir()
            || !(folder.starts_with(project)
                || self.worktree.is_none()
                    && self
                        .rules
                        .additional_directories()
                        .iter()
                        .any(|root| folder.starts_with(root)))
        {
            return Err("language server workspace lies outside the approved directories".into());
        }
        let uri = Url::from_file_path(&requested).map_err(|()| "cannot make a source file URI")?;
        let mut text = String::new();
        file.take(DOCUMENT_LIMIT + 1)
            .read_to_string(&mut text)
            .map_err(|error| format!("cannot read the source file: {error}"))?;
        if text.len() as u64 > DOCUMENT_LIMIT {
            return Err("source file exceeds 2 MiB".into());
        }
        Ok((
            server,
            Source {
                project: project.to_owned(),
                folder,
                uri,
                language,
                text,
                config,
            },
        ))
    }

    pub(super) fn open_source(&self, path: &Path, cx: &ToolContext) -> io::Result<(File, PathBuf)> {
        if self.worktree.is_some() {
            self.rules.open_worktree_file(&cx.cwd, path)
        } else {
            self.rules
                .open_workspace_file(&cx.cwd, path, &self.launch_roots)
        }
    }

    pub(super) fn permits_locations(&self, value: &Value) -> bool {
        match value {
            Value::Array(entries) => entries.iter().all(|entry| self.permits_locations(entry)),
            Value::Object(entries) => entries.iter().all(|(key, entry)| {
                if matches!(key.as_str(), "uri" | "targetUri")
                    && let Some(path) = entry
                        .as_str()
                        .and_then(|uri| Url::parse(uri).ok())
                        .and_then(|url| url.to_file_path().ok())
                {
                    match &self.worktree {
                        Some(root) => self.rules.open_worktree_file(root, &path).is_ok(),
                        None => self.rules.permits_context_file(&path),
                    }
                } else {
                    self.permits_locations(entry)
                }
            }),
            _ => true,
        }
    }

    pub(super) fn edit_source(
        &self,
        requested: &Path,
        actual: &Path,
        cx: &ToolContext,
    ) -> Option<(Arc<Server>, Source)> {
        if !self.available()
            || self.servers.route(requested).is_none()
            || requested.canonicalize().ok()?.as_path() != actual
        {
            return None;
        }
        self.source(requested, cx, true).ok()
    }
}
