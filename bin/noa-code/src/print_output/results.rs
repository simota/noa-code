use std::io::{self, Write};
use std::time::SystemTime;

use noa_code_core::{StopReason, TokenUsage};
use serde_json::{Value, json};

use super::content::{stop_reason, usage_json};
use super::{Format, Output, identify_event, write_line};
use crate::wall_clock::utc_timestamp;

pub(crate) fn write_startup_failure_result<W: Write>(
    writer: &mut W,
    reason: &str,
    message: &str,
    session_id: &str,
) -> io::Result<()> {
    let mut result = json!({
        "type": "result",
        "subtype": "error_during_execution",
        "is_error": true,
        "duration_ms": 0,
        "duration_api_ms": 0,
        "num_turns": 0,
        "usage": {
            "input_tokens": 0,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "output_tokens": 0,
        },
        "total_cost_usd": 0.0,
        "modelUsage": {},
        "errors": [message],
        "startup_failure_reason": reason,
    });
    identify_event(session_id, &mut result)?;
    write_line(writer, &result)
}

impl<W: Write> Output<W> {
    pub(crate) fn finish(&mut self, stop: &StopReason, report: &str) -> io::Result<()> {
        self.finish_result(stop, report, stop_reason(stop), None, None, None)
    }

    pub(crate) fn finish_with_answer(
        &mut self,
        stop: &StopReason,
        report: &str,
        answer: &Value,
    ) -> io::Result<()> {
        self.finish_result(stop, report, stop_reason(stop), None, Some(answer), None)
    }

    pub(crate) fn finish_deferred(
        &mut self,
        stop: &StopReason,
        report: &str,
        tool: Value,
    ) -> io::Result<()> {
        self.finish_result(stop, report, stop_reason(stop), None, None, Some(tool))
    }

    pub(crate) fn dropped_deferred_tool(&mut self, tool: Value) -> io::Result<()> {
        if self.format != Format::StreamJson {
            return Ok(());
        }
        let uuid = self.input_uuid.take();
        let replay = self.pending_replay.take();
        let result = self.finish_deferred(
            &StopReason::Other(noa_code_agent::TOOL_DEFERRED_UNAVAILABLE.into()),
            "",
            tool,
        );
        self.input_uuid = uuid;
        self.pending_replay = replay;
        result
    }

    pub(crate) fn finish_local(&mut self, report: &str, command: Option<&str>) -> io::Result<()> {
        self.finish_result(&StopReason::EndTurn, report, None, command, None, None)
    }

    pub(crate) fn unavailable_headless(&mut self, report: &str) -> io::Result<()> {
        self.replay_input()?;
        self.event(json!({
            "type": "assistant",
            "parent_tool_use_id": null,
            "timestamp": utc_timestamp(SystemTime::now()),
            "local_command_source": format!("<local-command-stdout>{report}</local-command-stdout>"),
            "local_command_outcome": {"kind": "unavailable_headless"},
            "message": {
                "type": "message",
                "role": "assistant",
                "model": "<synthetic>",
                "content": [{"type": "text", "text": report}],
                "stop_reason": "end_turn",
                "stop_sequence": null,
                "usage": usage_json(&TokenUsage::default()),
            },
        }));
        self.finish_local(report, None)
    }

    pub(crate) fn command_result(&mut self, report: &str, command: &str) -> io::Result<()> {
        self.replay_input()?;
        self.event(json!({
            "type": "assistant",
            "parent_tool_use_id": null,
            "local_command_source": format!("<local-command-stdout>{report}</local-command-stdout>"),
            "message": {
                "type": "message",
                "role": "assistant",
                "model": "<synthetic>",
                "content": [{"type": "text", "text": report}],
                "stop_reason": "end_turn",
            },
        }));
        self.finish_local(report, Some(command))
    }

    pub(crate) fn skill_shell_failure(
        &mut self,
        failure: &crate::tui::SkillShellFailure,
    ) -> io::Result<()> {
        self.replay_input()?;
        let report = &failure.report;
        let escaped = report
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        self.event(json!({
            "type": "assistant",
            "parent_tool_use_id": null,
            "local_command_source": format!("<local-command-stderr>{escaped}</local-command-stderr>"),
            "local_command_run": {"command": failure.name, "args": failure.arguments},
            "local_command_outcome": {"kind": "failed"},
            "message": {
                "type": "message",
                "role": "assistant",
                "model": "<synthetic>",
                "content": [{"type": "text", "text": report}],
                "stop_reason": "end_turn",
                "stop_sequence": null,
                "usage": usage_json(&TokenUsage::default()),
            },
        }));
        self.finish_local(report, None)
    }

    pub(crate) fn context_usage(&mut self, report: &str, data: Value) -> io::Result<()> {
        self.replay_input()?;
        let model = data["model"].clone();
        self.event(json!({
            "type": "assistant",
            "parent_tool_use_id": null,
            "local_command_source": "context",
            "message": {
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": [{"type": "text", "text": report}],
                "stop_reason": null,
            },
            "context_usage": data,
        }));
        self.finish_local(report, Some("context"))
    }

    fn finish_result(
        &mut self,
        stop: &StopReason,
        report: &str,
        stop_reason: Option<&str>,
        command: Option<&str>,
        answer: Option<&Value>,
        deferred: Option<Value>,
    ) -> io::Result<()> {
        self.emit_init();
        self.flush_stream_events();
        self.replay_input()?;
        let hook_stopped = matches!(stop, StopReason::Other(reason) if reason == noa_code_agent::TOOL_HOOK_STOPPED);
        let success = *stop == StopReason::EndTurn
            || hook_stopped
            || stop_reason == Some(noa_code_agent::TOOL_DEFERRED);
        let api_error = matches!(stop, StopReason::Failed(_));
        let api_error_kind = self.api_error_kind.take();
        let subtype = result_subtype(stop, hook_stopped, deferred.is_some());
        let (total_cost_usd, model_usage) = self.spend.result();
        let mut result = json!({
            "type": "result",
            "subtype": subtype,
            "is_error": !success,
            "stop_reason": stop_reason,
            "num_turns": self.turns,
            "duration_ms": self.created.elapsed().as_millis() as u64,
            "duration_api_ms": self.api_duration.as_millis() as u64,
            "usage": usage_json(&self.usage),
            "total_cost_usd": total_cost_usd,
            "modelUsage": model_usage,
        });
        self.add_background_result_fields(&mut result, stop_reason, command);
        if let Some(fast_mode) = &self.fast_mode_status {
            fast_mode.write_to(&mut result, &self.model, self.turns > 0);
        }
        let mut unchecked_denial = false;
        if let Some(denials) = &mut self.permission_denials {
            let taken = std::mem::take(denials);
            unchecked_denial = taken
                .iter()
                .any(|entry| entry.get("auto_mode_unchecked").is_some());
            result["permission_denials"] = json!(taken);
        }
        if subtype == "success" && unchecked_denial && !self.disable_unchecked_actions_error {
            result["is_error"] = json!(true);
        }
        if let Some(command) = command {
            result["local_command"] = json!(command);
        }
        let deferred_result = deferred.is_some();
        if let Some(tool) = deferred {
            result["deferred_tool_use"] = tool;
        }
        if success && let Some(answer) = answer {
            result["structured_output"] = answer.clone();
        }
        if let Some(uuid) = self.input_uuid.take() {
            result["user_message_uuid"] = json!(uuid);
            result["user_message_uuids"] = json!([uuid]);
        }
        if *stop == StopReason::Interrupted && self.format == Format::StreamJson {
            result["terminal_reason"] = json!("aborted_streaming");
        }
        if success || api_error || deferred_result {
            result["result"] = json!(report);
            if api_error {
                result["terminal_reason"] = json!("api_error");
                if let Some(kind) = api_error_kind {
                    result["api_error_kind"] = json!(kind);
                }
            }
        } else {
            result["errors"] = json!([if report.is_empty() {
                format!("{stop:?}")
            } else {
                report.to_owned()
            }]);
        }
        self.identify(&mut result)?;
        if let Some(error) = self.error.take() {
            return Err(error);
        }
        if let Some(delivery) = &self.subagent_delivery
            && let Some(error) = delivery.lock().expect("subagent output").error.take()
        {
            return Err(error);
        }
        if self.format == Format::Json && self.verbose {
            self.buffered_events.push(result);
            let events = Value::Array(std::mem::take(&mut self.buffered_events));
            self.line(&events)
        } else {
            self.line(&result)
        }
    }
    fn add_background_result_fields(
        &self,
        result: &mut Value,
        stop_reason: Option<&str>,
        command: Option<&str>,
    ) {
        if let Some(background) = &self.background_session {
            if stop_reason == Some("end_turn") || command == Some("config") {
                result["noa_time_format"] = json!(background.time_format.value());
            }
            if stop_reason == Some("end_turn") {
                result["noa_show_turn_duration"] = json!(background.show_turn_duration);
                if let Some(finished) = crate::wall_clock::unix_millis() {
                    result["noa_completed_at_ms"] = json!(finished);
                }
            }
        }
    }
}

fn result_subtype(stop: &StopReason, hook_stopped: bool, deferred: bool) -> &'static str {
    match stop {
        StopReason::EndTurn | StopReason::Failed(_) => "success",
        StopReason::Other(_) if hook_stopped => "success",
        StopReason::Other(_) if deferred => "success",
        StopReason::Other(reason) if reason == noa_code_agent::BUDGET_LIMIT_REACHED => {
            "error_max_budget_usd"
        }
        StopReason::Other(reason) if reason == noa_code_tools::StructuredOutput::MISSING => {
            "error_max_structured_output_retries"
        }
        StopReason::Other(reason) if reason.starts_with("stopped after ") => "error_max_turns",
        _ => "error_during_execution",
    }
}
