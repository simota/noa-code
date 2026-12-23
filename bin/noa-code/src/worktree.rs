use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::managed_sessions::random_session_id;

mod acquire;
mod background_removal;
mod base_commit;
mod change_request;
mod command;
mod create;
mod filters;
pub mod hooks;
mod identity;
mod inventory;
pub(crate) mod pane;
mod recorded;
mod repository;
pub(crate) mod session;
mod status;
mod subagent;
mod temporary;
#[cfg(test)]
mod tests;

pub(crate) use command::{current_branch, git, remote_host_and_path};
pub(crate) use filters::neutralize_checkout_filters;
pub(crate) use identity::{git_directory, metadata_identity};
pub use inventory::{location, verify_location};
pub use recorded::RecordedCheckout;
pub use repository::Repository;
pub(crate) use status::{
    WORKTREE_STATUS_TIMEOUT, WorktreeStatus, git_review_directory, git_status_snapshot,
    worktree_status,
};
pub use subagent::SubagentCheckout;
pub use temporary::Cleanup;

use acquire::unlock_owned;
use command::success;
use identity::{checkout_identity, directory_identity, same_directory};
use inventory::{directory, registration, revision, worktree_list};
use repository::worktree_name;

const SUBAGENT_LOCK: &str = "noa-code active subagent ";

const ORIGIN_HEAD: &str = "refs/remotes/origin/HEAD";
