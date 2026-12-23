use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use clap::ValueEnum;
use noa_code_core::TokenUsage;
use serde_json::{Value, json};

use crate::managed_sessions::random_session_id;
use crate::model_controls::FastModeStatus;
use crate::providers::SdkConnectionInfo;
use crate::settings::{model_restriction_message, report_model_restriction};
use crate::wall_clock::utc_timestamp;

mod background;
mod commands;
mod content;
mod control;
mod init;
mod results;
mod subagents;
#[cfg(test)]
mod tests;
mod turns;

use background::BackgroundSessionOutput;
pub(crate) use commands::{sdk_commands, sdk_skill_commands};
pub(crate) use content::canonical_tool;
pub(crate) use control::{
    control_response, empty_control_response, file_rewind_response, initialize_response,
    model_response, permission_mode_response, register_repo_root_response, supports_initialize,
    task_stop_response, value_control_response,
};
pub(crate) use results::write_startup_failure_result;
use subagents::SubagentDelivery;
pub(crate) use subagents::{SubagentOutput, SubagentTranscript};

const STREAM_CAPABILITIES: &[&str] = &[
    "interrupt_receipt_v1",
    "interrupt_cancel_queued_v1",
    "mcp_read_resource_v1",
    "mcp_tool_ui_meta_v1",
    "ask_user_question_unanswered_v1",
    "reload_plugins_refuse_if_busy_v1",
];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub(crate) enum Format {
    #[default]
    Text,
    Json,
    StreamJson,
}

pub(crate) type SdkModelResult = Result<String, SdkModelError>;

pub(crate) struct SdkModelError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
    pub(crate) model: Option<String>,
}

pub(crate) struct Output<W = io::Stdout> {
    writer: W,
    format: Format,
    verbose: bool,
    partial: bool,
    session_id: String,
    original_cwd: Option<PathBuf>,
    flag_betas: Vec<String>,
    connection_info: SdkConnectionInfo,
    model: String,
    fast_mode_status: Option<FastModeStatus>,
    fallback_model: Option<String>,
    agent: Option<String>,
    agents: Vec<String>,
    output_style: String,
    mcp_servers: Vec<Value>,
    mcp_errors: Vec<Value>,
    mcp_commands: Vec<String>,
    pending_init: Option<Value>,
    created: Instant,
    api_duration: Duration,
    turns: usize,
    usage: TokenUsage,
    latest_usage: TokenUsage,
    spend: crate::usage_view::Spend,
    input_uuid: Option<String>,
    pending_replay: Option<Value>,
    background_session: Option<Box<BackgroundSessionOutput>>,
    tool_responses: BTreeMap<String, Value>,
    permission_denials: Option<Vec<Value>>,
    buffered_events: Vec<Value>,
    subagent_delivery: Option<Arc<Mutex<SubagentDelivery>>>,
    error: Option<io::Error>,
    api_error_kind: Option<&'static str>,
    disable_unchecked_actions_error: bool,
    unchecked_no_check_in_session: bool,
    emit_session_state_events: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionState {
    Idle,
    Running,
    RequiresAction,
}

impl SessionState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::RequiresAction => "requires_action",
        }
    }
}

impl<W: Write> Output<W> {
    pub(crate) fn new(
        writer: W,
        format: Format,
        verbose: bool,
        partial: bool,
        session_id: String,
    ) -> Self {
        Self {
            writer,
            format,
            verbose,
            partial,
            session_id,
            original_cwd: None,
            flag_betas: Vec::new(),
            connection_info: SdkConnectionInfo::default(),
            model: String::new(),
            fast_mode_status: None,
            fallback_model: None,
            agent: None,
            agents: Vec::new(),
            output_style: "default".into(),
            mcp_servers: Vec::new(),
            mcp_errors: Vec::new(),
            mcp_commands: Vec::new(),
            pending_init: None,
            created: Instant::now(),
            api_duration: Duration::ZERO,
            turns: 0,
            usage: TokenUsage::default(),
            latest_usage: TokenUsage::default(),
            spend: crate::usage_view::Spend::default(),
            input_uuid: None,
            pending_replay: None,
            background_session: None,
            tool_responses: BTreeMap::new(),
            permission_denials: None,
            buffered_events: Vec::new(),
            subagent_delivery: None,
            error: None,
            api_error_kind: None,
            disable_unchecked_actions_error: std::env::var(
                "CLAUDE_CODE_DISABLE_UNCHECKED_ACTIONS_ERROR",
            )
            .ok()
            .as_deref()
                == Some("1"),
            unchecked_no_check_in_session: false,
            emit_session_state_events: false,
        }
    }

    pub(crate) fn with_session_state_events(mut self, enabled: bool) -> Self {
        self.emit_session_state_events = enabled;
        self
    }

    pub(crate) fn emit_session_state(&mut self, state: SessionState) {
        if self.emit_session_state_events && self.format == Format::StreamJson && self.verbose {
            self.event(json!({
                "type": "system",
                "subtype": "session_state_changed",
                "state": state.as_str(),
            }));
        }
    }

    pub(crate) fn has_unchecked_no_check_in_session(&self) -> bool {
        self.unchecked_no_check_in_session
    }

    pub(crate) fn with_spend(mut self, spend: crate::usage_view::Spend) -> Self {
        self.spend = spend;
        self
    }

    pub(crate) fn with_permission_denials(mut self, enabled: bool) -> Self {
        self.permission_denials = enabled.then(Vec::new);
        self
    }

    pub(crate) fn with_launch_metadata(
        mut self,
        original_cwd: Option<PathBuf>,
        flag_betas: Vec<String>,
    ) -> Self {
        self.original_cwd = original_cwd;
        self.flag_betas = flag_betas;
        self
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

    fn identify(&self, event: &mut Value) -> io::Result<()> {
        identify_event(&self.session_id, event)
    }

    pub(crate) fn event(&mut self, mut event: Value) {
        if let Some(denials) = &mut self.permission_denials
            && event["type"] == "system"
            && event["subtype"] == "permission_denied"
        {
            let unchecked = event
                .as_object()
                .and_then(|obj| obj.get("auto_mode_unchecked"))
                .cloned();
            if unchecked.as_ref().and_then(Value::as_str) == Some("no_check_in_session") {
                self.unchecked_no_check_in_session = true;
            }
            let mut entry = json!({
                "tool_name":event["tool_name"],
                "tool_use_id":event["tool_use_id"],
                "tool_input":event.as_object_mut().expect("permission denial").remove("tool_input"),
            });
            if let Some(unchecked) = unchecked {
                entry["auto_mode_unchecked"] = unchecked;
            }
            denials.push(entry);
        }
        self.emit_init();
        self.write_event(event);
    }

    fn write_event(&mut self, mut event: Value) {
        if !self.verbose || self.error.is_some() {
            return;
        }
        let result = self.identify(&mut event).and_then(|()| match self.format {
            Format::StreamJson => self.line(&event),
            Format::Json => {
                self.buffered_events.push(event);
                Ok(())
            }
            Format::Text => Ok(()),
        });
        self.error = result.err();
    }

    fn line(&mut self, value: &Value) -> io::Result<()> {
        write_line(&mut self.writer, value)
    }
}

pub(crate) fn startup_model_restriction(
    output: Option<&mut Output>,
    requested: &str,
    effective: &str,
) {
    let Some(output) = output else {
        report_model_restriction(requested, effective);
        return;
    };
    if output.format != Format::StreamJson {
        return;
    }
    let mut event = json!({
        "type": "system", "subtype": "informational", "level": "warning", "isMeta": false,
        "content": model_restriction_message(requested, effective),
        "model_restriction": {"requested_model": requested, "effective_model": effective, "at": "start"},
    });
    if let Some(timestamp) = utc_timestamp(SystemTime::now()) {
        event["timestamp"] = json!(timestamp);
    }
    output.buffered_events.push(event);
}

pub(crate) fn identify_event(session_id: &str, event: &mut Value) -> io::Result<()> {
    if event.get("uuid").is_none() {
        let uuid = random_session_id()?;
        if event["type"] == "assistant" {
            event["message"]["id"] = json!(format!("msg_{}", uuid.replace('-', "")));
        }
        event["uuid"] = json!(uuid);
    }
    event["session_id"] = json!(session_id);
    Ok(())
}

pub(crate) fn write_line(writer: &mut impl Write, value: &Value) -> io::Result<()> {
    let mut frame = serde_json::to_vec(value)?;
    frame.push(b'\n');
    writer.write_all(&frame)?;
    writer.flush()
}
