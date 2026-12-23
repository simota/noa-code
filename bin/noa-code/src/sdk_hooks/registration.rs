use std::sync::Arc;
use std::time::Duration;

use noa_code_tools::hooks;
use serde_json::Value;

use super::callback::Callback;
use super::elicitation_callbacks::ElicitationCallbacks;
use super::model_switch::ModelSwitchCallbacks;
use super::session::{EndReason, StartSource, session_end_timeout_override};
use super::{
    CONFIG_CHANGE, CWD_CHANGED, DIRECTORY_ADDED, FILE_CHANGED, INSTRUCTIONS_LOADED,
    MESSAGE_DISPLAY, NOTIFICATION, PERMISSION_DENIED, PERMISSION_REQUEST, POST_BATCH, POST_COMPACT,
    POST_TOOL, PRE_COMPACT, PRE_TOOL, PROMPT, PROMPT_EXPANSION, SESSION_END, SESSION_END_TIMEOUT,
    SESSION_START, STOP, STOP_FAILURE, SUBAGENT_START, SUBAGENT_STOP, TEAMMATE_IDLE, TOOL_FAILURE,
};
use crate::mcp::elicitation;
use crate::mcp::sdk::Host;
use crate::model_switch_hooks::{POST_MODEL_SWITCH, PRE_MODEL_SWITCH};

#[derive(Clone, Default)]
pub(crate) struct Hooks {
    pub(super) session_start: Arc<[Callback]>,
    pub(super) instructions_loaded: Arc<[Callback]>,
    pub(super) notification: Arc<[Callback]>,
    pub(super) file_changed: Arc<[Callback]>,
    pub(super) cwd_changed: Arc<[Callback]>,
    pub(super) directory_added: Arc<[Callback]>,
    pub(super) session_end: Arc<[Callback]>,
    pub(super) pre_compact: Arc<[Callback]>,
    pub(super) post_compact: Arc<[Callback]>,
    pub(super) pre_model_switch: Arc<[Callback]>,
    pub(super) post_model_switch: Arc<[Callback]>,
    pub(super) prompt: Arc<[Callback]>,
    pub(super) prompt_expansion: Arc<[Callback]>,
    pub(super) message_display: Arc<[Callback]>,
    pub(super) config_change: Arc<[Callback]>,
    pub(super) pre_tool: Arc<[Callback]>,
    pub(super) permission_request: Arc<[Callback]>,
    pub(super) permission_denied: Arc<[Callback]>,
    pub(super) post_tool: Arc<[Callback]>,
    pub(super) tool_failure: Arc<[Callback]>,
    pub(super) post_batch: Arc<[Callback]>,
    pub(super) stop: Arc<[Callback]>,
    pub(super) stop_failure: Arc<[Callback]>,
    pub(super) subagent_start: Arc<[Callback]>,
    pub(super) subagent_stop: Arc<[Callback]>,
    pub(super) teammate_idle: Arc<[Callback]>,
    pub(super) task_created: Arc<[Callback]>,
    pub(super) task_completed: Arc<[Callback]>,
    pub(crate) elicitation: ElicitationCallbacks,
}

const INVALID_HOOK_REGISTRATION: &str = "initialize: hooks must map hook events to arrays of matchers carrying hookCallbackIds arrays and string matchers";

fn callback_ids(matcher: &Value) -> Result<&[Value], String> {
    matcher["hookCallbackIds"]
        .as_array()
        .filter(|ids| {
            (matcher["matcher"].is_null() || matcher["matcher"].is_string())
                && ids.iter().all(Value::is_string)
        })
        .map(Vec::as_slice)
        .ok_or_else(|| INVALID_HOOK_REGISTRATION.into())
}

fn callback_timeout(value: &Value, default: Duration) -> Duration {
    let seconds = match value {
        Value::Null | Value::Bool(false) => return default,
        Value::Bool(true) => Some(1.0),
        Value::Number(number) if number.as_f64() == Some(0.0) => return default,
        Value::String(value) if value.is_empty() => return default,
        value => callback_timeout_number(value),
    };
    seconds
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .filter(|timeout| !timeout.is_zero())
        .unwrap_or(Duration::from_millis(1))
}

fn callback_timeout_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(value) => value.trim().parse().ok(),
        Value::Array(values) => match values.as_slice() {
            [value] => callback_timeout_number(value),
            _ => None,
        },
        _ => None,
    }
}

impl Hooks {
    pub(crate) fn parse(value: &Value) -> Result<Self, String> {
        if value.is_null() {
            return Ok(Self::default());
        }
        let events = value.as_object().ok_or(INVALID_HOOK_REGISTRATION)?;
        let mut prompt = Vec::new();
        let mut prompt_expansion = Vec::new();
        let mut message_display = Vec::new();
        let mut config_change = Vec::new();
        let mut session_start = Vec::new();
        let mut instructions_loaded = Vec::new();
        let mut notification = Vec::new();
        let mut file_changed = Vec::new();
        let mut cwd_changed = Vec::new();
        let mut directory_added = Vec::new();
        let mut session_end = Vec::new();
        let mut pre_compact = Vec::new();
        let mut post_compact = Vec::new();
        let mut pre_model_switch = Vec::new();
        let mut post_model_switch = Vec::new();
        let mut pre_tool = Vec::new();
        let mut permission_request = Vec::new();
        let mut permission_denied = Vec::new();
        let mut post_tool = Vec::new();
        let mut tool_failure = Vec::new();
        let mut post_batch = Vec::new();
        let mut stop = Vec::new();
        let mut stop_failure = Vec::new();
        let mut subagent_start = Vec::new();
        let mut subagent_stop = Vec::new();
        let mut teammate_idle = Vec::new();
        let mut task_created = Vec::new();
        let mut task_completed = Vec::new();
        let mut elicitation = Vec::new();
        let mut elicitation_result = Vec::new();
        for (event, matchers) in events {
            let matchers = matchers.as_array().ok_or(INVALID_HOOK_REGISTRATION)?;
            let (callbacks, default_timeout) = match event.as_str() {
                PROMPT => (&mut prompt, Duration::from_secs(30)),
                PROMPT_EXPANSION => (&mut prompt_expansion, Duration::from_secs(600)),
                MESSAGE_DISPLAY => (
                    &mut message_display,
                    hooks::command_event_timeout(MESSAGE_DISPLAY),
                ),
                CONFIG_CHANGE => (
                    &mut config_change,
                    hooks::command_event_timeout(CONFIG_CHANGE),
                ),
                SESSION_START => (&mut session_start, Duration::from_secs(600)),
                INSTRUCTIONS_LOADED => (&mut instructions_loaded, Duration::from_secs(600)),
                NOTIFICATION => (&mut notification, Duration::from_secs(600)),
                FILE_CHANGED => (&mut file_changed, Duration::from_secs(600)),
                CWD_CHANGED => (&mut cwd_changed, Duration::from_secs(600)),
                DIRECTORY_ADDED => (&mut directory_added, Duration::from_secs(600)),
                SESSION_END => (
                    &mut session_end,
                    session_end_timeout_override().unwrap_or(SESSION_END_TIMEOUT),
                ),
                PRE_COMPACT => (&mut pre_compact, Duration::from_secs(600)),
                POST_COMPACT => (&mut post_compact, Duration::from_secs(600)),
                PRE_MODEL_SWITCH => (&mut pre_model_switch, Duration::from_secs(30)),
                POST_MODEL_SWITCH => (&mut post_model_switch, Duration::from_secs(30)),
                PRE_TOOL => (&mut pre_tool, Duration::from_secs(600)),
                PERMISSION_REQUEST => (&mut permission_request, Duration::from_secs(600)),
                PERMISSION_DENIED => (&mut permission_denied, Duration::from_secs(600)),
                POST_TOOL => (&mut post_tool, Duration::from_secs(600)),
                TOOL_FAILURE => (&mut tool_failure, Duration::from_secs(600)),
                POST_BATCH => (&mut post_batch, Duration::from_secs(600)),
                STOP => (&mut stop, Duration::from_secs(600)),
                STOP_FAILURE => (&mut stop_failure, Duration::from_secs(600)),
                SUBAGENT_START => (&mut subagent_start, Duration::from_secs(600)),
                SUBAGENT_STOP => (&mut subagent_stop, Duration::from_secs(600)),
                TEAMMATE_IDLE => (&mut teammate_idle, Duration::from_secs(600)),
                "TaskCreated" => (&mut task_created, Duration::from_secs(600)),
                "TaskCompleted" => (&mut task_completed, Duration::from_secs(600)),
                elicitation::EVENT => (&mut elicitation, Duration::from_secs(600)),
                elicitation::RESULT => (&mut elicitation_result, Duration::from_secs(600)),
                _ => {
                    for matcher in matchers {
                        callback_ids(matcher)?;
                    }
                    continue;
                }
            };
            for matcher in matchers {
                let ids = callback_ids(matcher)?;
                let timeout = callback_timeout(&matcher["timeout"], default_timeout);
                let block_on_failure =
                    !matcher["onFailure"].is_null() && matcher["onFailure"] != "continue";
                for id in ids {
                    callbacks.push(Callback {
                        id: id.as_str().expect("validated hook callback ID").to_owned(),
                        timeout,
                        block_on_failure: block_on_failure && can_block_on_failure(event),
                        matcher: takes_matcher(event)
                            .then(|| matcher["matcher"].as_str().map(Arc::from))
                            .flatten(),
                    });
                }
            }
        }
        Ok(Self {
            prompt: prompt.into(),
            prompt_expansion: prompt_expansion.into(),
            message_display: message_display.into(),
            config_change: config_change.into(),
            session_start: session_start.into(),
            instructions_loaded: instructions_loaded.into(),
            notification: notification.into(),
            file_changed: file_changed.into(),
            cwd_changed: cwd_changed.into(),
            directory_added: directory_added.into(),
            session_end: session_end.into(),
            pre_compact: pre_compact.into(),
            post_compact: post_compact.into(),
            pre_model_switch: pre_model_switch.into(),
            post_model_switch: post_model_switch.into(),
            pre_tool: pre_tool.into(),
            permission_request: permission_request.into(),
            permission_denied: permission_denied.into(),
            post_tool: post_tool.into(),
            tool_failure: tool_failure.into(),
            post_batch: post_batch.into(),
            stop: stop.into(),
            stop_failure: stop_failure.into(),
            subagent_start: subagent_start.into(),
            subagent_stop: subagent_stop.into(),
            teammate_idle: teammate_idle.into(),
            task_created: task_created.into(),
            task_completed: task_completed.into(),
            elicitation: ElicitationCallbacks {
                before: elicitation.into(),
                after: elicitation_result.into(),
            },
        })
    }

    pub(crate) fn has_prompt(&self) -> bool {
        !self.prompt.is_empty() || !self.prompt_expansion.is_empty()
    }

    pub(crate) fn model_switch(&self, host: &Host) -> Option<ModelSwitchCallbacks> {
        if self.pre_model_switch.is_empty() && self.post_model_switch.is_empty() {
            return None;
        }
        Some(ModelSwitchCallbacks {
            host: host.clone(),
            before: self.pre_model_switch.clone(),
            after: self.post_model_switch.clone(),
        })
    }

    fn has_session_start(&self, source: StartSource) -> bool {
        self.session_start
            .iter()
            .any(|callback| callback.matches(source.name()))
    }

    pub(crate) fn needs_session_start(&self, source: StartSource) -> bool {
        self.has_session_start(source) || source != StartSource::Compact && self.has_file_changed()
    }

    pub(crate) fn has_file_changed(&self) -> bool {
        !self.file_changed.is_empty()
    }

    pub(crate) fn has_config_change(&self) -> bool {
        !self.config_change.is_empty()
    }

    pub(crate) fn has_skill_config_change(&self) -> bool {
        self.config_change.iter().any(|hook| hook.matches("skills"))
    }

    pub(crate) fn file_change_matchers(&self) -> impl Iterator<Item = &str> {
        self.file_changed
            .iter()
            .filter_map(|callback| callback.matcher.as_deref())
    }

    pub(crate) fn has_compaction_hooks(&self) -> bool {
        !self.pre_compact.is_empty()
            || !self.post_compact.is_empty()
            || self.has_session_start(StartSource::Compact)
    }

    pub(crate) fn has_session_end(&self, reason: EndReason) -> bool {
        self.session_end
            .iter()
            .any(|callback| callback.matches(reason.name()))
    }
}

fn can_block_on_failure(event: &str) -> bool {
    !matches!(
        event,
        SESSION_START
            | INSTRUCTIONS_LOADED
            | NOTIFICATION
            | FILE_CHANGED
            | CWD_CHANGED
            | DIRECTORY_ADDED
            | MESSAGE_DISPLAY
            | SESSION_END
            | POST_COMPACT
            | POST_MODEL_SWITCH
            | STOP
            | STOP_FAILURE
            | PERMISSION_DENIED
            | SUBAGENT_START
            | SUBAGENT_STOP
            | TEAMMATE_IDLE
            | "TaskCompleted"
    )
}

fn takes_matcher(event: &str) -> bool {
    matches!(
        event,
        PRE_TOOL
            | PROMPT_EXPANSION
            | CONFIG_CHANGE
            | SESSION_START
            | INSTRUCTIONS_LOADED
            | NOTIFICATION
            | FILE_CHANGED
            | DIRECTORY_ADDED
            | SESSION_END
            | PRE_COMPACT
            | POST_COMPACT
            | PRE_MODEL_SWITCH
            | POST_MODEL_SWITCH
            | PERMISSION_REQUEST
            | PERMISSION_DENIED
            | POST_TOOL
            | TOOL_FAILURE
            | STOP_FAILURE
            | SUBAGENT_START
            | SUBAGENT_STOP
            | elicitation::EVENT
            | elicitation::RESULT
    )
}
