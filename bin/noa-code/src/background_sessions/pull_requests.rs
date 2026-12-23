use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use lookup::refresh;
use noa_code_core::{ToolOutput, async_trait};
use noa_code_tools::PermissionRules;
use noa_code_tools::hooks::{BashObserver, BashRun};
use tracker::inspect;

use super::links::Request;
use crate::background_tasks::Tasks;

mod branch_watch;
mod current_branch;
mod github;
mod lookup;
mod records;
mod status;
mod tracker;

pub(crate) use branch_watch::{BranchIndicator, BranchStatus, BranchWatch, changes_branch_status};
use current_branch::CurrentBranch;
use lookup::{run, view_command};
pub(super) use records::{linked_to, path, read};
pub(crate) use status::Status;
pub(crate) use tracker::Tracker;

pub(crate) type Requests = BTreeMap<Request, Status>;

const FILE: &str = "pull-requests.json";
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(4);
const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const BRANCH_CHECK_INTERVAL: Duration = Duration::from_secs(2);
const PUSH_RETRIES: u8 = 5;
const STATUS_FIELDS: &str = "url,state,isDraft,reviewDecision,mergeStateStatus,statusCheckRollup";
const GH_AUTH_REQUIRED_EXIT_CODE: i32 = 4;

pub(crate) struct Observer {
    pub(crate) tasks: Tasks,
    pub(crate) rules: Arc<PermissionRules>,
    pub(crate) previous: Option<Arc<dyn BashObserver>>,
}

pub(crate) fn start_refresh(tasks: &Tasks, cwd: &Path, rules: &Arc<PermissionRules>) {
    let Some(job) = tasks
        .run_directory()
        .and_then(Path::parent)
        .map(Path::to_owned)
    else {
        return;
    };
    let (tasks, cwd, rules) = (tasks.clone(), cwd.to_owned(), rules.clone());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(REFRESH_INTERVAL).await;
            let _tracker = tasks.pull_requests().lock().await;
            if let Err(error) = refresh(&job, &cwd, Programs::default(), &rules).await {
                eprintln!("Cannot refresh session pull requests: {error}");
            }
        }
    });
}

#[async_trait]
impl BashObserver for Observer {
    async fn run(&self, cwd: &Path, command: &str, work: BashRun<'_>) -> ToolOutput {
        let output = match &self.previous {
            Some(previous) => previous.run(cwd, command, work).await,
            None => work.await,
        };
        if !output.is_error {
            self.tasks.refresh_branch_after(command);
        }
        let Some(job) = self.tasks.run_directory().and_then(Path::parent) else {
            return output;
        };
        if !output.is_error
            && !self.rules.has_read_restrictions()
            && let Some((directory, event)) = inspect(cwd, command, &output.content)
            && let Ok(directory) = self.rules.change_directory_target(cwd, &directory)
        {
            let mut tracker = self.tasks.pull_requests().lock().await;
            if let Err(error) = tracker
                .observe(job, directory, event, Programs::default(), &self.rules)
                .await
            {
                eprintln!("Cannot save session pull requests: {error}");
            }
        }
        output
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Forge {
    GitHub,
    GitLab,
}

impl Forge {
    fn program(self) -> &'static str {
        match self {
            Self::GitHub => "gh",
            Self::GitLab => "glab",
        }
    }
}

#[derive(Clone, Copy)]
struct Programs<'a> {
    github: &'a OsStr,
    gitlab: &'a OsStr,
}

impl Default for Programs<'_> {
    fn default() -> Self {
        Self {
            github: OsStr::new("gh"),
            gitlab: OsStr::new("glab"),
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Target {
    GitHubBranch(String),
    Checkout {
        forge: Forge,
        reference: Option<String>,
        repository: Option<String>,
    },
    Known(Request),
}

enum Event {
    Checkout(Target),
    Push(Vec<String>),
    Reported(Vec<Request>),
    FollowUp,
}

struct Snapshot {
    request: Request,
    status: Status,
    open: bool,
}

#[cfg(test)]
mod tests;
