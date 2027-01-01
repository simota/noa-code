use std::ffi::{CString, OsString, c_char, c_int};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::{managed_sessions, settings};

mod agent_view;
mod attach;
mod attachment;
mod attachment_decisions;
mod attachment_requests;
mod carried;
mod child_tasks;
pub(crate) mod daemon;
mod file_links;
pub(crate) mod idle;
mod input_records;
mod job_channel;
mod job_details;
mod job_spawn;
mod job_storage;
mod launching;
pub(crate) mod links;
mod listing;
mod logs;
mod peek;
pub(crate) mod plugins;
pub(crate) mod pull_requests;
mod record_cache;
mod removal;
mod replies;
mod reply_delivery;
mod shell_job;
mod transcripts;
mod workers;

use attach::Frames;
use reply_delivery::{encode_frame, prompt_frame};
use transcripts::lookup;
use workers::{request_stop, wait_for_stop};

pub(crate) use agent_view::{
    AgentViewActivity, agent_view_hook_context, agent_view_rows, first_prompt_contains,
    link_matches, main_agent_matches, pull_request_sessions, record_agent_view_result,
};
pub(crate) use attach::{
    AttachOutcome, PreparedAttachment, RestartConfirmation, attach, attach_running_conversation,
};
pub(crate) use attachment::{Attachment, AttachmentState};
pub(crate) use attachment_decisions::approval_request;
pub(crate) use child_tasks::{
    ChildTask, child_lock_record, open_recorded_child_lock, register_child_task,
};
pub(crate) use file_links::{FileLinkClient, resolved_file_link};
pub(crate) use input_records::{
    Input, PendingApproval, activity, attachment_started, has_attachment, origin,
    record_main_agent, record_subagent_activity, save_checkout, save_cwd, save_provisional_name,
    wait_for_goal_attachment, wait_for_peer_review_display,
};
pub(crate) use launching::{
    CarriedWork, Launch, copy_foreground, handoff, launch, launch_shell, resume_saved,
};
pub(crate) use listing::{
    group_by_directory, list, pinned, rename, rename_transcript, reorder_sessions, save_grouping,
    session_order, session_position, toggle_pin,
};
pub(crate) use logs::{local_command_notice, logs, loop_wakeup_notice};
pub(crate) use peek::{PeekQuestion, peek, preview};
pub(crate) use record_cache::input_first_text;
pub(crate) use removal::{RemovalTarget, lock_purge_data, purge_workspace, remove};
pub(crate) use reply_delivery::{ReplyOutcome, reply, reply_to_peek_question, resume_reply};
pub(crate) use transcripts::{
    BackgroundTranscriptState, conversation_transcript, conversation_transcripts,
    job_for_transcript, open_conversation, running_conversation, saved_session, session_transcript,
};
pub(crate) use workers::{
    bg_exit_handoff_disabled, host_executable, respawn, stop, supervise_worker,
};

pub(crate) struct AgentViewResult {
    pub(crate) id: String,
    pub(crate) failed: bool,
    pub(crate) scheduled: bool,
    pub(crate) missing_gateway: bool,
}

impl AgentViewResult {
    pub(super) fn read(file: File) -> Option<Self> {
        let value: Value = serde_json::from_reader(file).ok()?;
        Some(Self {
            id: value["id"].as_str()?.to_owned(),
            failed: value["failed"].as_bool()?,
            scheduled: value["scheduled"].as_bool()?,
            missing_gateway: value["missingGateway"] == true,
        })
    }
}

pub(crate) fn create_private_fifo(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    type Mode = std::ffi::c_ushort;
    #[cfg(not(target_os = "macos"))]
    type Mode = std::ffi::c_uint;
    unsafe extern "C" {
        fn mkfifo(path: *const c_char, mode: Mode) -> c_int;
    }

    let name = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    if unsafe { mkfifo(name.as_ptr(), 0o600) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(crate) struct PrivateFifo(pub(crate) PathBuf);

impl PrivateFifo {
    pub(crate) fn create(path: PathBuf) -> io::Result<Self> {
        create_private_fifo(&path)?;
        Ok(Self(path))
    }
}

impl Drop for PrivateFifo {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

const POLL: Duration = Duration::from_millis(50);
const WORKER_STARTUP: Duration = Duration::from_secs(5);
const SUPERVISOR_POLL: Duration = Duration::from_millis(100);
const FORCE_STOP_TIMEOUT: Duration = Duration::from_secs(2);
const SHELL_RETENTION: Duration = Duration::from_secs(300);
const ACTIVE_SUBAGENTS: &str = "active-subagents";
const CARRIED_SCHEDULES: &str = "carried-schedules";
const MAIN_AGENT: &str = "main-agent.json";
const PEER_REVIEW_DISPLAYED: &str = "peer-review-displayed";
const LAUNCH_RESTRICTIONS: &str = "launch-restrictions.json";
pub(crate) const CANCEL_LOOP_WAKEUP: &str = "cancel_loop_wakeup";
pub(crate) const RENAME_SESSION: &str = "rename_background_session";
pub(crate) const MODEL_CONTROL: &str = "background_model_control";
pub(crate) const MODEL_PICKER: &str = "background_model_picker";
pub(crate) const SESSION_STATUS: &str = "background_session_status";
pub(crate) const RESOLVE_FILE_LINK: &str = "background_resolve_file_link";
pub(crate) const KILL_AGENTS: &str = "background_kill_agents";
pub(crate) const USAGE_REPORT: &str = "background_usage_report";
pub(crate) const RUN_COMMAND_BINDING: &str = "background_run_command_binding";
pub(crate) const ATTACHED_PERMISSION: &str = "noa_attached_permission";
pub(crate) const COMMAND_BINDING_NOTICE: &str = "background_command_binding_notice";
pub(crate) const RECALL_QUEUE: &str = "noa_recall_queue";

pub(crate) struct Job {
    directory: PathBuf,
    run: PathBuf,
}

fn open_private_job_file(path: &Path, directory: &Path) -> io::Result<File> {
    let file = noa_code_core::read_path::open_canonical_regular_file(path)?;
    let metadata = file.metadata()?;
    if metadata.uid() != directory.metadata()?.uid() || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Expected a private background session file.",
        ));
    }
    Ok(file)
}

pub(crate) fn jobs_directory(state: &Path) -> PathBuf {
    state.join("background-sessions")
}

const RUN_PREFIX: &str = "run-";

fn run_name(generation: &str) -> String {
    format!("{RUN_PREFIX}{generation}")
}

pub(crate) fn run_generation(run: &Path) -> Option<&str> {
    run.file_name()?.to_str()?.strip_prefix(RUN_PREFIX)
}

fn create_marker(path: &Path) -> io::Result<()> {
    match new_file(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        result => result.map(drop),
    }
}

fn remove_marker(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn root() -> io::Result<PathBuf> {
    let directory = jobs_directory(&managed_sessions::state_directory()?);
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    settings::private_directory(&directory)?
        .ok_or_else(|| io::Error::other("Background sessions require a private state directory."))
}

pub(crate) fn new_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

pub(crate) fn original_args(args: Vec<OsString>) -> impl Iterator<Item = OsString> {
    std::iter::once(OsString::from("noa-code")).chain(args)
}

#[cfg(test)]
mod tests;
