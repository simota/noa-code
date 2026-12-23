use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use noa_code_core::read_path::{check_read_descriptor_path, open_read_descriptor};
use noa_code_core::{PlanDraftCheckpoint, Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{ClaudePermissionMode, PermissionRules};

pub(crate) use noa_code_core::MAX_PLAN_BYTES;

#[derive(Default)]
pub struct PlanFile {
    current: RwLock<Option<SessionPlan>>,
    configured: Option<(PathBuf, PathBuf)>,
    default_directory: Option<PathBuf>,
}

enum SessionPlan {
    Draft(Arc<PlanDraft>),
    Approved(Arc<PlanDraft>),
}

pub struct PlanDraft {
    path: PathBuf,
    _temporary: Option<TempDir>,
}

impl PlanFile {
    pub fn with_directories(
        configured: Option<(PathBuf, PathBuf)>,
        default_directory: Option<PathBuf>,
    ) -> Self {
        Self {
            configured,
            default_directory,
            ..Self::default()
        }
    }

    pub fn draft(&self) -> Option<Arc<PlanDraft>> {
        match self.current.read().expect("session plan").as_ref() {
            Some(SessionPlan::Draft(draft)) => Some(draft.clone()),
            _ => None,
        }
    }

    pub fn current(&self) -> Option<Arc<PlanDraft>> {
        match self.current.read().expect("session plan").as_ref()? {
            SessionPlan::Draft(plan) | SessionPlan::Approved(plan) => Some(plan.clone()),
        }
    }

    pub fn approve(&self) {
        let mut current = self.current.write().expect("session plan");
        if let Some(SessionPlan::Draft(draft)) = current.as_ref() {
            *current = Some(SessionPlan::Approved(draft.clone()));
        }
    }

    pub fn restore_approved(&self, text: &str) -> io::Result<()> {
        if text.len() > MAX_PLAN_BYTES {
            return Err(io::Error::other("plan exceeds 64 KiB"));
        }
        let plan = temporary_plan(Some(text))?;
        *self.current.write().expect("session plan") = Some(SessionPlan::Approved(Arc::new(plan)));
        Ok(())
    }

    pub fn end(&self) {
        self.current.write().expect("session plan").take();
    }

    pub fn start(&self, initial: Option<&str>) -> io::Result<()> {
        let text = initial.unwrap_or_default();
        if text.len() > MAX_PLAN_BYTES {
            return Err(io::Error::other("plan exceeds 64 KiB"));
        }
        let preferred = self
            .configured
            .as_ref()
            .map(|(root, relative)| project_directory(root, relative))
            .transpose()?
            .flatten();
        let directory = if let Some(directory) = preferred {
            Some(directory)
        } else if let Some(default) = &self.default_directory {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(default)?;
            Some(default.canonicalize()?)
        } else {
            None
        };
        let draft = if let Some(directory) = directory {
            let mut file = tempfile::Builder::new()
                .prefix("noa-code-plan-")
                .suffix(".md")
                .rand_bytes(16)
                .permissions(fs::Permissions::from_mode(0o600))
                .tempfile_in(directory)?;
            if file.path().canonicalize()? != file.path() {
                return Err(io::Error::other("plan directory changed"));
            }
            file.write_all(text.as_bytes())?;
            let (_, path) = file.keep()?;
            PlanDraft {
                path,
                _temporary: None,
            }
        } else {
            temporary_plan(initial)?
        };
        *self.current.write().expect("session plan") = Some(SessionPlan::Draft(Arc::new(draft)));
        Ok(())
    }
}

fn temporary_plan(text: Option<&str>) -> io::Result<PlanDraft> {
    let directory = tempfile::Builder::new()
        .prefix("noa-code-plan-")
        .tempdir_in(noa_code_core::internal_temp_dir().canonicalize()?)?;
    let path = directory.path().join("plan.md");
    if let Some(text) = text {
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?
            .write_all(text.as_bytes())?;
    }
    Ok(PlanDraft {
        path,
        _temporary: Some(directory),
    })
}

fn project_directory(root: &Path, relative: &Path) -> io::Result<Option<PathBuf>> {
    let mut current = root.to_owned();
    for part in relative.components() {
        let Component::Normal(part) = part else {
            return Ok(None);
        };
        let next = current.join(part);
        match next.canonicalize() {
            Ok(found) if found.starts_with(root) && found.is_dir() => current = found,
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match next.symlink_metadata() {
                    Ok(_) => return Ok(None),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                DirBuilder::new().mode(0o700).create(&next)?;
                current = next;
            }
            Err(error) => return Err(error),
        }
    }
    let directory = current.canonicalize()?;
    Ok(directory.starts_with(root).then_some(directory))
}

impl PlanDraft {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read(&self) -> io::Result<String> {
        self.check_path()?;
        let mut content = String::new();
        match open_read_descriptor(&self.path) {
            Ok(file) => {
                let metadata = file.metadata()?;
                if !metadata.is_file()
                    || metadata.nlink() != 1
                    || self.path.canonicalize()? != self.path
                {
                    return Err(io::Error::other("expected a private regular plan file"));
                }
                check_read_descriptor_path(&file, &self.path)?;
                file.take(MAX_PLAN_BYTES as u64 + 1)
                    .read_to_string(&mut content)?;
                if content.len() > MAX_PLAN_BYTES {
                    return Err(io::Error::other("plan exceeds 64 KiB"));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(content)
    }

    pub(crate) fn check_path(&self) -> io::Result<()> {
        let parent = self.path.parent().expect("plan directory");
        if parent.canonicalize()? != parent {
            return Err(io::Error::other("plan directory changed"));
        }
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) if metadata.is_file() && metadata.nlink() == 1 => Ok(()),
            Ok(_) => Err(io::Error::other("expected a private regular plan file")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PlanAction {
    Enter,
    Exit,
}

impl PlanAction {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Enter => "EnterPlanMode",
            Self::Exit => "ExitPlanMode",
        }
    }
}

pub struct PlanTool<F> {
    action: PlanAction,
    rules: Arc<PermissionRules>,
    handle: F,
}

impl<F> PlanTool<F> {
    pub fn new(action: PlanAction, rules: Arc<PermissionRules>, handle: F) -> Self {
        Self {
            action,
            rules,
            handle,
        }
    }
}

#[async_trait]
impl<F> Tool for PlanTool<F>
where
    F: Fn(PlanAction, &mut PlanDraftCheckpoint<'_>) -> Result<ToolOutput, String> + Send + Sync,
{
    fn spec(&self) -> ToolSpec {
        let (description, input_schema) = match self.action {
            PlanAction::Enter => (
                "Enter plan mode to inspect the workspace before proposing changes. Call this by itself.",
                json!({"type":"object","properties":{},"additionalProperties":false}),
            ),
            PlanAction::Exit => (
                "Present the completed plan for user review and request permission to implement it. Call this by itself.",
                json!({"type":"object","properties":{}}),
            ),
        };
        ToolSpec {
            name: self.action.name().into(),
            description: description.into(),
            input_schema,
        }
    }

    fn available(&self) -> bool {
        let planning = self.rules.active_mode() == Some(ClaudePermissionMode::Plan);
        (self.action == PlanAction::Exit) == planning
            && !self.rules.prompts_disabled()
            && self.rules.permits_tool(self.action.name())
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    fn must_be_called_alone(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        self.execute(input, &mut |_| Ok(()))
    }

    async fn run_serial(
        &self,
        input: Value,
        _: &ToolContext,
        _: bool,
        checkpoint: &mut PlanDraftCheckpoint<'_>,
    ) -> (ToolOutput, Option<PathBuf>) {
        (self.execute(input, checkpoint), None)
    }
}

impl<F> PlanTool<F>
where
    F: Fn(PlanAction, &mut PlanDraftCheckpoint<'_>) -> Result<ToolOutput, String> + Send + Sync,
{
    fn execute(&self, input: Value, checkpoint: &mut PlanDraftCheckpoint<'_>) -> ToolOutput {
        if !self.available() {
            return ToolOutput::error("plan mode tool is unavailable");
        }
        if !input
            .as_object()
            .is_some_and(|fields| self.action == PlanAction::Exit || fields.is_empty())
        {
            return ToolOutput::error("expected an object");
        }
        match (self.handle)(self.action, checkpoint) {
            Ok(output) => output,
            Err(text) => ToolOutput::error(text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PermissionMode, ProtectedPaths, default_tools_with_plan};

    #[test]
    fn a_restored_draft_has_its_own_private_file() {
        let source_file = PlanFile::default();
        source_file.start(Some("# Draft\n調査の計画\n")).unwrap();
        let source = source_file.draft().unwrap();
        let fork_file = PlanFile::default();
        fork_file.start(Some(&source.read().unwrap())).unwrap();
        let fork = fork_file.draft().unwrap();
        assert_ne!(source.path(), fork.path());
        assert_eq!(fork.path().metadata().unwrap().mode() & 0o777, 0o600);
        source_file.start(None).unwrap();
        drop(source);
        assert_eq!(fork.read().unwrap(), "# Draft\n調査の計画\n");
    }

    #[test]
    fn named_plan_drafts_remain_in_the_selected_directory_after_rotation() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let plans = root.join("docs/plans");
        let file = PlanFile::with_directories(Some((root, "docs/plans".into())), None);
        assert!(!plans.exists());
        file.start(Some("first plan")).unwrap();
        let first = file.draft().unwrap().path().to_path_buf();
        file.start(Some("next plan")).unwrap();
        let next = file.draft().unwrap().path().to_path_buf();
        drop(file);
        assert_eq!(first.parent(), Some(plans.as_path()));
        assert_eq!(next.parent(), Some(plans.as_path()));
        assert_ne!(first, next);
        assert_eq!(fs::read_to_string(first).unwrap(), "first plan");
        assert_eq!(fs::read_to_string(&next).unwrap(), "next plan");
        assert_eq!(next.metadata().unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn plans_directory_symlinks_cannot_create_files_outside_the_project() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let fallback = tempfile::tempdir().unwrap();
        let project = project.path().canonicalize().unwrap();
        let fallback = fallback.path().canonicalize().unwrap();
        std::os::unix::fs::symlink(outside.path(), project.join("plans")).unwrap();
        let plan = PlanFile::with_directories(
            Some((project, "plans/subdirectory".into())),
            Some(fallback.clone()),
        );
        plan.start(Some("draft")).unwrap();
        assert_eq!(
            plan.draft().unwrap().path().parent(),
            Some(fallback.as_path())
        );
        assert!(!outside.path().join("subdirectory").exists());
    }

    #[tokio::test]
    async fn planning_can_write_read_and_edit_only_its_markdown_draft() {
        let workspace = tempfile::tempdir().unwrap();
        let cx = ToolContext {
            cwd: workspace.path().canonicalize().unwrap(),
        };
        let file = Arc::new(PlanFile::default());
        file.start(None).unwrap();
        let plan = file.draft().unwrap();
        let mut rules = PermissionRules::default();
        rules
            .add_settings(
                &cx.cwd,
                &cx.cwd,
                false,
                json!({"permissions":{
                    "blockReadsOutsideWorkingDirectories":true,
                    "blockWritesOutsideWorkingDirectories":true,
                }})
                .as_object()
                .unwrap(),
            )
            .unwrap();
        rules.set_mode(Some(ClaudePermissionMode::Plan)).unwrap();
        let tools = default_tools_with_plan(
            PermissionMode::WorkspaceWrite,
            |_| panic!("the plan draft needs no additional prompt"),
            ProtectedPaths::default(),
            Arc::new(rules),
            Some(file),
        );
        let tool = |name| tools.iter().find(|tool| tool.spec().name == name).unwrap();
        assert!(tool("write").available());
        assert!(
            tool("write")
                .run(json!({"path":"other.md","content":"blocked"}), &cx)
                .await
                .is_error
        );
        assert!(!cx.cwd.join("other.md").exists());
        assert!(
            !tool("write")
                .run(json!({"path":plan.path(),"content":"Draft proposal"}), &cx)
                .await
                .is_error
        );
        assert!(
            !tool("edit")
                .run(
                    json!({"path":plan.path(),"old":"Draft","new":"Revised"}),
                    &cx
                )
                .await
                .is_error
        );
        let read = tool("read").run(json!({"path":plan.path()}), &cx).await;
        assert!(!read.is_error);
        assert!(read.content.contains("Revised proposal"));
        assert_eq!(plan.read().unwrap(), "Revised proposal");
        assert_eq!(plan.path.metadata().unwrap().mode() & 0o777, 0o600);
    }

    #[tokio::test]
    async fn compaction_reads_only_the_permitted_session_plan() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = workspace.path().canonicalize().unwrap();
        let cx = ToolContext { cwd: cwd.clone() };
        let file = Arc::new(PlanFile::with_directories(
            Some((cwd.clone(), "plans".into())),
            None,
        ));
        file.start(Some("Starting draft")).unwrap();
        let plan = file.draft().unwrap();
        fs::write(plan.path(), "Edited draft").unwrap();
        file.approve();
        assert!(file.draft().is_none());
        let tools = default_tools_with_plan(
            PermissionMode::WorkspaceWrite,
            |_| panic!("compaction should read only authorized context"),
            ProtectedPaths::default(),
            Arc::new(PermissionRules::default()),
            Some(file.clone()),
        );
        let read = tools
            .iter()
            .find(|tool| tool.spec().name == "read")
            .unwrap();
        let context = read.context_after_compaction(&cx).await;
        assert_eq!(context.len(), 1);
        assert!(context[0].ends_with("\n\nEdited draft"));
        for access in ["ask", "deny"] {
            let mut rules = PermissionRules::default();
            let settings = json!({"permissions":{(access):["Read(./plans/**)"]}});
            rules
                .add_settings(&cwd, &cwd, false, settings.as_object().unwrap())
                .unwrap();
            let tools = default_tools_with_plan(
                PermissionMode::WorkspaceWrite,
                |_| panic!("compaction should not request permission"),
                ProtectedPaths::default(),
                Arc::new(rules),
                Some(file.clone()),
            );
            let denied = tools
                .iter()
                .find(|tool| tool.spec().name == "read")
                .unwrap();
            assert!(
                denied.context_after_compaction(&cx).await.is_empty(),
                "{access}"
            );
        }
        fs::remove_file(plan.path()).unwrap();
        let other = cwd.join("other.md");
        fs::write(&other, "Contents of a different file.").unwrap();
        std::os::unix::fs::symlink(other, plan.path()).unwrap();
        assert!(read.context_after_compaction(&cx).await.is_empty());
        file.restore_approved("Saved approval").unwrap();
        assert!(file.draft().is_none());
        assert!(read.context_after_compaction(&cx).await[0].ends_with("\n\nSaved approval"));
    }

    #[tokio::test]
    async fn the_plan_draft_cannot_be_redirected_through_a_link() {
        let workspace = tempfile::tempdir().unwrap();
        let target = workspace.path().join("existing.md");
        fs::write(&target, "existing").unwrap();
        let cx = ToolContext {
            cwd: workspace.path().to_owned(),
        };
        let file = Arc::new(PlanFile::default());
        file.start(None).unwrap();
        let plan = file.draft().unwrap();
        std::os::unix::fs::symlink(&target, plan.path()).unwrap();
        let rules = Arc::new(PermissionRules::default());
        rules.set_mode(Some(ClaudePermissionMode::Plan)).unwrap();
        let tools = default_tools_with_plan(
            PermissionMode::WorkspaceWrite,
            |_| false,
            ProtectedPaths::default(),
            rules,
            Some(file),
        );
        let write = tools
            .iter()
            .find(|tool| tool.spec().name == "write")
            .unwrap();
        let result = write
            .run(json!({"path":plan.path(),"content":"new content"}), &cx)
            .await;
        assert!(result.is_error);
        assert!(result.content.contains("private regular plan file"));
        assert!(plan.read().is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "existing");
    }
}
