use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use noa_code_core::{ToolContext, ToolDiagnostics};

use crate::permissions::Access;
use crate::read_state::FileStamp;
use crate::{Approval, PermissionMode, PermissionRules, PlanDraft, PlanFile, ProtectedPaths};

pub(crate) static FILE_CHANGES: Mutex<()> = Mutex::new(());
const MAX_WRITE_ORIGINAL_BYTES: u64 = 10 * 1024 * 1024;
const MAX_LINE_ENDING_NEIGHBORS: usize = 256;
const MAX_LINE_ENDING_SAMPLE_BYTES: u64 = 64 * 1024;
pub const MAX_FILE_REVIEW_BYTES: u64 = 512 * 1024;

mod change;
mod input;
mod install;
mod line_endings;
mod target;
#[cfg(test)]
mod tests;
mod tool;

pub use input::edit_versions;
use target::can_review_creation;

tokio::task_local! {
    static FILE_REVIEW_ENABLED: ();
    static FILE_PROPOSAL: Option<Arc<FileProposal>>;
}

pub struct FileProposal {
    pub path: PathBuf,
    pub before: String,
    pub after: String,
    requested: PathBuf,
    stamp: Option<FileStamp>,
    accepted: OnceLock<String>,
}

impl FileProposal {
    pub fn is_current(&self, rules: &PermissionRules, cwd: &Path) -> bool {
        match &self.stamp {
            Some(stamp) => rules
                .open_workspace_file(cwd, &self.requested, &[])
                .and_then(|(file, _)| file.metadata())
                .is_ok_and(|metadata| FileStamp::new(&metadata) == *stamp),
            None => can_review_creation(rules, cwd, &self.requested, &self.path),
        }
    }

    pub fn accept(&self, content: String) {
        self.accepted.set(content).expect("one diff decision");
    }
}

pub async fn with_file_review<T>(work: impl Future<Output = T>) -> T {
    FILE_REVIEW_ENABLED.scope((), work).await
}

pub fn file_proposal() -> Option<Arc<FileProposal>> {
    FILE_PROPOSAL.try_with(Clone::clone).ok().flatten()
}

#[async_trait]
pub trait FileChangeFeedback: Send + Sync {
    fn read_before_change(
        &self,
        requested: &Path,
        actual: &Path,
        cx: &ToolContext,
    ) -> Option<String>;

    async fn diagnostics(
        &self,
        requested: &Path,
        actual: &Path,
        previous: Option<&str>,
        cx: &ToolContext,
    ) -> Option<ToolDiagnostics>;
}

#[derive(Clone)]
pub struct FileChange {
    mode: PermissionMode,
    kind: ChangeKind,
    approve: Approval,
    protected: ProtectedPaths,
    rules: Arc<PermissionRules>,
    plan: Option<Arc<PlanFile>>,
    feedback: Option<Arc<dyn FileChangeFeedback>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChangeKind {
    Edit,
    Write,
    Notebook,
}

impl ChangeKind {
    fn tool(self) -> &'static str {
        match self {
            Self::Edit => "edit",
            Self::Write => "write",
            Self::Notebook => "NotebookEdit",
        }
    }

    fn approval_name(self) -> &'static str {
        match self {
            Self::Edit => "Edit",
            Self::Write => "Write",
            Self::Notebook => "NotebookEdit",
        }
    }
}

struct Target {
    requested: PathBuf,
    actual: PathBuf,
    plan: Option<Arc<PlanDraft>>,
    access: Access,
    protected: bool,
    memory: bool,
    memory_approved: bool,
    review: Option<Arc<FileProposal>>,
}
