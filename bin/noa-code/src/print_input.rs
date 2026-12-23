use std::collections::VecDeque;
use std::io::{self, BufRead};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use clap::ValueEnum;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use noa_code_agent::RecalledPrompt;
use noa_code_tools::checkpoints::FileCheckpoints;
use noa_code_tools::{FilePermissions, ReadState};
use serde_json::{Map, Value};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::{JoinHandle, JoinSet};

use crate::background_tasks::Tasks;
use crate::context_view::FullContext;
use crate::mcp;
use crate::permission_controls;
use crate::print_output::SdkModelResult;
use crate::sdk_hooks::Hooks;
use crate::settings::{managed::ParentSettings, sdk::AppliedModel};

mod background;
mod commands;
mod control;
mod file_rewind;
mod frames;
mod model_switch;
mod next_input;
mod queue;
mod reload;
mod running;
mod sdk_host;
#[cfg(test)]
mod tests;
mod user_input;
mod workspace;

pub(crate) use commands::MainAgent;
use commands::{AgentChange, CommandCatalog};
pub(crate) use file_rewind::{FileRewind, file_rewind_plan};
use frames::{Frame, FrameReader};
pub(crate) use frames::{read_clipboard_at, read_recalled_clipboard};
pub(crate) use model_switch::{drive_model_command, settings_request_needs_model};
use queue::QueuedInputs;
pub(crate) use queue::TurnQueue;
use reload::Reload;
pub(crate) use reload::{PluginReloadRequest, PluginSource};
pub(crate) use user_input::{BoundCommand, ClipboardInput, UserInput};
use workspace::WorkspaceRegistration;

pub(crate) const MAX_FRAME_BYTES: usize = 10 * 1024 * 1024;
const MAX_PENDING_OPERATIONS: usize = 8;
const MAX_ACTIVE_FILE_READS: usize = 2;

#[derive(Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum Format {
    #[default]
    Text,
    StreamJson,
}

type RecallRecorder = Box<dyn Fn(&[RecalledPrompt]) -> io::Result<()> + Send + Sync>;

pub(crate) struct Stream {
    frames: mpsc::Receiver<io::Result<Frame>>,
    deferred_model_frames: VecDeque<(Frame, usize)>,
    deferred_model_bytes: usize,
    pending_model_switch: Option<(String, Value)>,
    input_closed: bool,
    ending: bool,
    inputs: Arc<Mutex<QueuedInputs>>,
    turn_queue: Option<TurnQueue>,
    goal_turn: Option<crate::goal::TurnControl>,
    read_error: Option<io::Error>,
    replay: bool,
    workspace: Option<WorkspaceRegistration>,
    permissions: Option<permission_controls::Controls>,
    background: Option<Tasks>,
    background_input: Option<PathBuf>,
    background_plugins: Vec<crate::background_sessions::plugins::Directory>,
    recall_recorder: Option<RecallRecorder>,
    file_rewind: Option<(FileRewind, FileCheckpoints)>,
    mcp: mcp::Connections,
    ide: Option<crate::ide::Session>,
    mcp_host: mcp::sdk::Host,
    mcp_wire: mcp::sdk::Wire,
    hooks: Hooks,
    launch: crate::settings::LaunchMode,
    observer_input: Option<mpsc::UnboundedReceiver<Value>>,
    observer_callbacks: FuturesUnordered<BoxFuture<'static, ()>>,
    output_styles: Option<crate::output_styles::Catalog>,
    initialized: bool,
    sdk_discovery: JoinSet<()>,
    operations: JoinSet<ControlResult>,
    live_usage: Option<crate::usage_view::LiveReport>,
    usage_reports: VecDeque<(&'static str, JoinHandle<String>)>,
    usage_limits: Option<JoinHandle<String>>,
    file_reads: JoinSet<ControlResult>,
    file_read_slots: Arc<Semaphore>,
    file_read_state: ReadState,
    pending_reload: Option<(String, Reload)>,
    command_catalog: Option<CommandCatalog>,
    flag_overrides: Map<String, Value>,
    pending_flag_permissions: Option<Box<FilePermissions>>,
    pending_flag_hooks: Option<Value>,
    pending_agent: Option<Box<AgentChange>>,
    prompt_suggestion: Option<crate::prompt_suggestions::Work>,
}

type ControlResult = (String, Result<Option<Value>, String>);

pub(crate) enum SessionResponse {
    Model(SdkModelResult),
    Ack(Result<(), String>),
    Context(Result<Value, String>),
    CountContext(Box<FullContext>),
    AppliedModel(Option<AppliedModel>),
    LoopWakeup(Result<bool, String>),
    AttachedModelNotice(String),
    ModelPicker(Result<crate::model_controls::ModelPickerReply, String>),
}

impl Stream {
    pub(crate) fn spawn(
        reader: impl BufRead + Send + 'static,
        replay: bool,
        allow_empty: bool,
    ) -> io::Result<Self> {
        let (send, frames) = mpsc::channel(1);
        std::thread::Builder::new()
            .name("print-input".into())
            .spawn(move || {
                let mut reader = FrameReader {
                    reader,
                    line: 0,
                    offset: 0,
                    allow_empty,
                };
                loop {
                    match reader.read_frame() {
                        Ok(Some(frame)) => {
                            if send.blocking_send(Ok(frame)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            let _ = send.blocking_send(Err(error));
                            break;
                        }
                    }
                }
            })?;
        let (mcp_host, mcp_wire) = mcp::sdk::channel();
        Ok(Self {
            frames,
            deferred_model_frames: VecDeque::new(),
            deferred_model_bytes: 0,
            pending_model_switch: None,
            input_closed: false,
            ending: false,
            inputs: Arc::default(),
            turn_queue: None,
            goal_turn: None,
            read_error: None,
            replay,
            workspace: None,
            permissions: None,
            background: None,
            background_input: None,
            background_plugins: Vec::new(),
            recall_recorder: None,
            file_rewind: None,
            mcp: mcp::Connections::default(),
            ide: None,
            mcp_host,
            mcp_wire,
            hooks: Hooks::default(),
            launch: crate::settings::LaunchMode::default(),
            observer_input: None,
            observer_callbacks: FuturesUnordered::new(),
            output_styles: None,
            initialized: false,
            sdk_discovery: JoinSet::new(),
            operations: JoinSet::new(),
            live_usage: None,
            usage_reports: VecDeque::new(),
            usage_limits: None,
            file_reads: JoinSet::new(),
            file_read_slots: Arc::new(Semaphore::new(MAX_ACTIVE_FILE_READS)),
            file_read_state: ReadState::default(),
            pending_reload: None,
            command_catalog: None,
            flag_overrides: Map::new(),
            pending_flag_permissions: None,
            pending_flag_hooks: None,
            pending_agent: None,
            prompt_suggestion: None,
        })
    }

    pub(crate) fn replay(&self) -> bool {
        self.replay
    }

    pub(crate) async fn await_initialize(
        &mut self,
        expect_managed: bool,
    ) -> io::Result<Option<Option<ParentSettings>>> {
        let Some(frame) = self.frames.recv().await.transpose()? else {
            return Ok(None);
        };
        let Frame::Control { id, mut request } = frame else {
            return Err(initialize_first());
        };
        if request["subtype"] != "initialize" {
            return Err(initialize_first());
        }
        let parent = if expect_managed {
            let values = request["managedSettings"].as_object().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData,
                    "--managed-settings-in-initialize requires initialize.managedSettings to be a JSON object.")
            })?;
            Some(ParentSettings::from_object(values))
        } else {
            None
        };
        request
            .as_object_mut()
            .expect("initialize request")
            .remove("managedSettings");
        self.deferred_model_frames
            .push_back((Frame::Control { id, request }, 0));
        Ok(Some(parent))
    }

    pub(crate) fn with_launch_mode(mut self, mode: crate::settings::LaunchMode) -> Self {
        self.launch = mode;
        self
    }

    pub(crate) fn configure_permission_modes(&mut self, controls: permission_controls::Controls) {
        self.permissions = Some(controls);
    }

    pub(crate) fn set_output_styles(&mut self, styles: crate::output_styles::Catalog) {
        self.output_styles = Some(styles);
    }

    pub(crate) fn configure_ide(&mut self, ide: Option<crate::ide::Session>) {
        self.ide = ide;
    }

    pub(crate) fn ending(&self) -> bool {
        self.ending
    }

    pub(crate) fn file_read_state(&self) -> &ReadState {
        &self.file_read_state
    }
}

fn initialize_first() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "--await-initialize requires the initialize control request as the first stdin line, and the first line is a different message.",
    )
}
