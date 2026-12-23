use std::io::{self, Write};
use std::path::PathBuf;

use serde_json::{Value, json};

use super::{STREAM_CAPABILITIES, SdkModelResult, write_line};
use crate::settings::sdk::AppliedModel;

pub(crate) fn supports_initialize(request: &Value) -> bool {
    request.as_object().is_some_and(|fields| {
        fields.iter().all(|(key, value)| match key.as_str() {
            "subtype" | "hooks" => true,
            "sdkMcpServers" => value
                .as_array()
                .is_some_and(|servers| servers.iter().all(Value::is_string)),
            _ => false,
        })
    })
}

pub(crate) fn control_response(
    writer: &mut impl Write,
    id: &str,
    request: &Value,
    queued: &[&str],
) -> io::Result<()> {
    let subtype = request["subtype"].as_str();
    let response = match subtype {
        Some("interrupt") if request["cancel_queued"] == true => json!({
            "subtype": "success",
            "request_id": id,
            "response": { "still_queued": [], "cancelled": queued },
        }),
        Some("interrupt") => json!({
            "subtype": "success",
            "request_id": id,
            "response": { "still_queued": queued },
        }),
        _ => json!({
            "subtype": "error",
            "request_id": id,
            "error": "Unsupported stream control request or initialization options",
            "error_code": "unsupported_request",
        }),
    };
    write_control_response(writer, response)
}

pub(crate) fn initialize_response(
    writer: &mut impl Write,
    id: &str,
    hooks_applied: bool,
    (style, styles): &(String, Vec<String>),
    commands: &[Value],
    agents: &[Value],
    applied: Option<&AppliedModel>,
) -> io::Result<()> {
    let mut response = json!({
            "commands": commands,
            "agents": agents,
            "output_style": style,
            "available_output_styles": styles,
            "models": [],
            "account": {},
            "capabilities": STREAM_CAPABILITIES,
            "hook_on_failure_supported": true,
    });
    if hooks_applied {
        response["hooks_applied"] = json!(true);
    }
    if let Some(applied) = applied {
        applied
            .fast_mode
            .write_to(&mut response, &applied.model, false);
    }
    value_control_response(writer, id, Ok(response))
}

pub(crate) fn register_repo_root_response(
    writer: &mut impl Write,
    id: &str,
    result: Result<PathBuf, String>,
) -> io::Result<()> {
    let response = match result {
        Ok(directory) => json!({
            "subtype": "success",
            "request_id": id,
            "response": {"directory": directory.to_string_lossy()},
        }),
        Err(error) => json!({
            "subtype": "error",
            "request_id": id,
            "error": format!("register_repo_root: {error}"),
        }),
    };
    write_control_response(writer, response)
}

pub(crate) fn permission_mode_response(
    writer: &mut impl Write,
    id: &str,
    result: Result<&str, (&str, &str)>,
) -> io::Result<()> {
    let response = match result {
        Ok(mode) => json!({
            "subtype":"success", "request_id":id, "response":{"mode":mode}
        }),
        Err((code, reason)) => json!({
            "subtype":"error", "request_id":id, "error_code":code,
            "error":format!("Cannot set permission mode: {reason}")
        }),
    };
    write_control_response(writer, response)
}

pub(crate) fn model_response(
    writer: &mut impl Write,
    id: &str,
    result: SdkModelResult,
) -> io::Result<()> {
    let response = match result {
        Ok(model) => json!({"subtype":"success","request_id":id,"response":{"model":model}}),
        Err(error) => {
            let mut response = json!({"subtype":"error","request_id":id,"error":error.message,"error_code":error.code});
            if let Some(model) = error.model {
                response["model"] = json!(model);
            }
            response
        }
    };
    write_control_response(writer, response)
}

pub(crate) fn task_stop_response(
    writer: &mut impl Write,
    id: &str,
    result: Result<String, String>,
) -> io::Result<()> {
    let response = match result {
        Ok(task_id) => json!({"subtype":"success","request_id":id,"response":{"task_id":task_id}}),
        Err(error) => json!({"subtype":"error","request_id":id,"error":error}),
    };
    write_control_response(writer, response)
}

pub(crate) fn value_control_response(
    writer: &mut impl Write,
    id: &str,
    result: Result<Value, String>,
) -> io::Result<()> {
    let response = match result {
        Ok(value) => json!({"subtype":"success","request_id":id,"response":value}),
        Err(error) => json!({"subtype":"error","request_id":id,"error":error}),
    };
    write_control_response(writer, response)
}

pub(crate) fn empty_control_response(
    writer: &mut impl Write,
    id: &str,
    result: Result<(), String>,
) -> io::Result<()> {
    if let Err(error) = result {
        return value_control_response(writer, id, Err(error));
    }
    write_control_response(writer, json!({"subtype":"success","request_id":id}))
}

pub(crate) fn file_rewind_response(
    writer: &mut impl Write,
    id: &str,
    result: Result<Value, String>,
    dry_run: bool,
) -> io::Result<()> {
    let response = match result {
        Ok(report) => json!({"subtype":"success","request_id":id,"response":report}),
        Err(error) if dry_run => json!({
            "subtype":"success", "request_id":id, "response":{"canRewind":false,"error":error},
        }),
        Err(error) => json!({"subtype":"error","request_id":id,"error":error}),
    };
    write_control_response(writer, response)
}

fn write_control_response(writer: &mut impl Write, response: Value) -> io::Result<()> {
    write_line(
        writer,
        &json!({"type":"control_response","response":response}),
    )
}
