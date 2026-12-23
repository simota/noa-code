use std::ffi::OsStr;
use std::fs;
use std::future::Future;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::PermissionRules;

pub const INDEX_FILE: &str = "MEMORY.md";
pub const INDEX_BYTES: usize = 25 * 1024;
pub const INDEX_LINES: usize = 200;

#[derive(Clone)]
pub struct MemoryDirectory {
    requested: PathBuf,
    resolved: PathBuf,
    repository_supplied: bool,
    modified_timestamp: Option<fn() -> Option<String>>,
}

impl MemoryDirectory {
    pub fn new(path: &Path, repository_supplied: bool) -> io::Result<Self> {
        let requested = std::path::absolute(path)?;
        let resolved = resolve_directory(&requested)?;
        Ok(Self {
            requested,
            resolved,
            repository_supplied,
            modified_timestamp: None,
        })
    }

    pub fn with_modified_timestamp(mut self, timestamp: fn() -> Option<String>) -> Self {
        self.modified_timestamp = Some(timestamp);
        self
    }

    pub fn path(&self) -> &Path {
        &self.requested
    }

    pub fn index_target(&self) -> Option<PathBuf> {
        self.target(&self.requested.join(INDEX_FILE))
    }

    pub fn is_bound_to(&self, base: &Path) -> bool {
        self.requested.strip_prefix(base).is_ok_and(|relative| {
            resolve_directory(base).is_ok_and(|root| self.resolved == root.join(relative))
        })
    }

    pub fn prepare(&self) -> io::Result<()> {
        if resolve_directory(&self.requested)? != self.resolved {
            return Err(io::Error::other("memory directory changed"));
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.resolved)
    }

    pub(crate) fn target(&self, requested: &Path) -> Option<PathBuf> {
        if requested.extension() != Some(OsStr::new("md"))
            || requested.parent()? != self.requested
            || resolve_directory(&self.requested).ok()? != self.resolved
        {
            return None;
        }
        let target = self.resolved.join(requested.file_name()?);
        match fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.is_file() => Some(target),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Some(target),
            _ => None,
        }
    }

    pub(crate) fn preapproves(&self, rules: &PermissionRules, cwd: &Path, path: &Path) -> bool {
        !self.repository_supplied || rules.contains_workspace_path(cwd, path)
    }

    pub(crate) fn stamp_modified(&self, text: &mut String) -> bool {
        self.modified_timestamp
            .and_then(|timestamp| timestamp())
            .is_some_and(|timestamp| {
                noa_code_core::frontmatter::set_frontmatter_plain_scalar(
                    text, "modified", &timestamp,
                )
            })
    }
}

fn resolve_directory(path: &Path) -> io::Result<PathBuf> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let actual = path.canonicalize()?;
            if actual.is_dir() {
                Ok(actual)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    "expected a memory directory",
                ))
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or(io::ErrorKind::NotFound)?;
            let name = path.file_name().ok_or(io::ErrorKind::NotFound)?;
            Ok(resolve_directory(parent)?.join(name))
        }
        Err(error) => Err(error),
    }
}

tokio::task_local! {
    static CURRENT: Option<MemoryDirectory>;
}

pub async fn with_directory<T>(
    directory: Option<MemoryDirectory>,
    work: impl Future<Output = T>,
) -> T {
    CURRENT.scope(directory, work).await
}

pub(crate) fn current() -> Option<MemoryDirectory> {
    CURRENT.try_with(Clone::clone).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClaudePermissionMode, PermissionMode};
    use noa_code_core::{ToolContext, ToolDisposition};
    use serde_json::json;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::Arc;

    #[tokio::test]
    async fn writing_and_editing_memory_refreshes_the_modified_field_and_reports_it() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let memory = root.join("memory");
        let cx = ToolContext { cwd: root.clone() };
        let (tools, _) = crate::session_tools_with_file_feedback(
            PermissionMode::WorkspaceWrite,
            |_| false,
            Default::default(),
            Default::default(),
            None,
            None,
        );
        let write = tools
            .iter()
            .find(|tool| tool.spec().name == "write")
            .unwrap();
        let edit = tools
            .iter()
            .find(|tool| tool.spec().name == "edit")
            .unwrap();
        let topic = memory.join("testing.md");
        let original =
            "---\r\nname: Testing\r\nextra:\r\n  modified: nested\r\n---\r\nUse pnpm.\r\n";
        let created = "---\r\nname: Testing\r\nextra:\r\n  modified: nested\r\nmodified: 2026-12-05T00:00:00.001Z\r\n---\r\nUse pnpm.\r\n";
        let first = MemoryDirectory::new(&memory, false)
            .unwrap()
            .with_modified_timestamp(|| Some("2026-12-05T00:00:00.001Z".into()));
        let output = with_directory(
            Some(first),
            write.run(json!({"path":topic, "content":original}), &cx),
        )
        .await;
        let ToolDisposition::Completed(Some(response)) = output.disposition else {
            panic!("{}", output.content);
        };
        assert_eq!(fs::read_to_string(&topic).unwrap(), created);
        assert_eq!(response["content"], created);

        let second = MemoryDirectory::new(&memory, false)
            .unwrap()
            .with_modified_timestamp(|| Some("2026-12-05T00:00:01.002Z".into()));
        with_directory(Some(second), async {
            let output = edit
                .run(json!({"path":topic,"old":"Use pnpm.","new":"Use cargo."}), &cx)
                .await;
            let ToolDisposition::Completed(Some(response)) = output.disposition else {
                panic!("{}", output.content);
            };
            let edited = "---\r\nname: Testing\r\nextra:\r\n  modified: nested\r\nmodified: 2026-12-05T00:00:01.002Z\r\n---\r\nUse cargo.\r\n";
            assert_eq!(fs::read_to_string(&topic).unwrap(), edited);
            assert_eq!(response["originalFile"], created);
            let lines: Vec<_> = response["structuredPatch"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|hunk| hunk["lines"].as_array().unwrap())
                .collect();
            assert!(lines.contains(&&json!("-modified: 2026-12-05T00:00:00.001Z\r")));
            assert!(lines.contains(&&json!("+modified: 2026-12-05T00:00:01.002Z\r")));
            assert!(lines.contains(&&json!("+Use cargo.\r")));

            let index = memory.join(INDEX_FILE);
            let index_text = "- [Testing](testing.md)\r\n";
            assert!(!write.run(json!({"path":index,"content":index_text}), &cx).await.is_error);
            assert_eq!(fs::read_to_string(index).unwrap(), index_text);
            let ordinary = root.join("ordinary.md");
            assert!(!write.run(json!({"path":ordinary,"content":original}), &cx).await.is_error);
            assert_eq!(fs::read_to_string(ordinary).unwrap(), original);
        })
        .await;
    }

    #[tokio::test]
    async fn memory_file_approval_is_scoped_to_markdown_and_preserves_denials() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let cwd = root.join("project");
        let memory = root.join("memory");
        fs::create_dir(&cwd).unwrap();
        let mut rules = PermissionRules::default();
        let denied = format!("Write(/{}/blocked.md)", memory.display());
        let settings = json!({"permissions":{
            "blockWritesOutsideWorkingDirectories":true,
            "deny":[denied]
        }});
        rules
            .add_settings(&cwd, &cwd, false, settings.as_object().unwrap())
            .unwrap();
        rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
        let (tools, _) = crate::session_tools_with_file_feedback(
            PermissionMode::WorkspaceWrite,
            |_| false,
            Default::default(),
            Arc::new(rules),
            None,
            None,
        );
        let cx = ToolContext { cwd };
        let write = tools
            .iter()
            .find(|tool| tool.spec().name == "write")
            .unwrap();
        let read = tools
            .iter()
            .find(|tool| tool.spec().name == "read")
            .unwrap();
        let index = memory.join(INDEX_FILE);
        let scoped = MemoryDirectory::new(&memory, false).unwrap();

        let update = json!({"path":index,"content":"- A fixture preference\n"});
        assert!(write.run(update.clone(), &cx).await.is_error);
        assert!(
            with_directory(
                Some(MemoryDirectory::new(&memory, true).unwrap()),
                write.run(update.clone(), &cx)
            )
            .await
            .is_error
        );
        assert!(!memory.exists());

        with_directory(Some(scoped), async {
            assert!(!write.run(update, &cx).await.is_error);
            assert_eq!(
                fs::metadata(&index).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let recalled = read.run(json!({"path":index}), &cx).await;
            assert!(!recalled.is_error && recalled.content.contains("A fixture preference"));

            let external = root.join("elsewhere.md");
            fs::write(&external, "Keep this file.").unwrap();
            symlink(&external, memory.join("alias.md")).unwrap();
            for file in ["blocked.md", "outside.txt", "alias.md"] {
                let result = write
                    .run(json!({"path":memory.join(file),"content":"changed"}), &cx)
                    .await;
                assert!(result.is_error, "{file}: {}", result.content);
            }
            assert!(!memory.join("blocked.md").exists());
            assert!(!memory.join("outside.txt").exists());
            assert_eq!(fs::read_to_string(external).unwrap(), "Keep this file.");

            let oversized = "entry\n".repeat(INDEX_LINES + 1);
            let result = write
                .run(json!({"path":index,"content":oversized}), &cx)
                .await;
            assert!(
                result.is_error && result.content.contains("Shorten it"),
                "{}",
                result.content
            );
            assert_eq!(fs::read_to_string(&index).unwrap(), oversized);
        })
        .await;
        assert!(read.run(json!({"path":index}), &cx).await.is_error);
    }
}
