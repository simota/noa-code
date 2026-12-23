use std::io::{self, Write};

use serde_json::{Value, json};

use super::{MAX_PENDING_OPERATIONS, QueuedInputs, Reload, SessionResponse, Stream};
use crate::print_output::{
    control_response, empty_control_response, file_rewind_response, model_response,
    permission_mode_response, register_repo_root_response, supports_initialize, task_stop_response,
    value_control_response,
};

mod flag_settings;
mod initialize;
mod operations;
mod worker;

impl Stream {
    pub(super) async fn respond(
        &mut self,
        writer: &mut impl Write,
        id: String,
        mut request: Value,
        session: &mut impl AsyncFnMut(&Value) -> SessionResponse,
        busy: bool,
    ) -> io::Result<()> {
        if self.background_input.is_some()
            && Box::pin(self.respond_to_worker(writer, &id, &request, session, busy)).await?
        {
            return Ok(());
        }
        if request["subtype"] == "apply_flag_settings" {
            return Box::pin(self.apply_flag_settings(writer, &id, request, session, busy)).await;
        }
        if request["subtype"] == "reload_plugins" {
            if self.launch.safe {
                return value_control_response(
                    writer,
                    &id,
                    Err("Plugin reload is disabled in safe mode".into()),
                );
            }
            self.pending_reload = self
                .plugin_reload_request(writer, &id, &request, busy)?
                .map(|request| (id, Reload::Plugins(request)));
            return Ok(());
        }
        if request["subtype"] == "reload_output_styles" {
            self.pending_reload = Some((id, Reload::OutputStyles));
            return Ok(());
        }
        if matches!(
            request["subtype"].as_str(),
            Some("get_settings" | "update_settings")
        ) {
            let mut applied = if super::settings_request_needs_model(&request)
                && let SessionResponse::AppliedModel(model) = session(&request).await
            {
                model
            } else {
                None
            };
            if let Some(applied) = &mut applied
                && let Some(model) = self
                    .pending_agent
                    .as_ref()
                    .and_then(|agent| agent.reported_model.as_ref())
            {
                applied.model.clone_from(model);
            }
            let operation = if request["subtype"] == "get_settings" {
                Reload::ReadSettings(applied)
            } else {
                Reload::UpdateSettings(request, applied)
            };
            self.pending_reload = Some((id, operation));
            return Ok(());
        }
        if request["subtype"] == "reload_skills"
            && let Some(catalog) = &self.command_catalog
        {
            catalog.files.reload_skills();
            self.publish_command_changes(writer)?;
            let catalog = self.command_catalog.as_ref().expect("SDK command catalog");
            return value_control_response(writer, &id, Ok(json!({"skills":catalog.skills})));
        }
        if request["subtype"] == "end_session" {
            self.ending = true;
            *self.inputs.lock().expect("queued inputs") = QueuedInputs::default();
            self.pending_reload = None;
            self.pending_flag_permissions = None;
            self.pending_flag_hooks = None;
            self.pending_agent = None;
            return empty_control_response(writer, &id, Ok(()));
        }
        if request["subtype"] == "initialize"
            && let Some(fields) = request.as_object_mut()
        {
            fields.remove("managedSettings");
        }
        if request["subtype"] == "initialize" && supports_initialize(&request) {
            return Box::pin(self.initialize(writer, &id, &request, session)).await;
        }
        if request["subtype"] == "get_context_usage"
            && !request["detail"].is_null()
            && request["detail"] != "summary"
            && request["detail"] != "full"
        {
            return value_control_response(
                writer,
                &id,
                Err("get_context_usage: detail must be 'summary' or 'full'".into()),
            );
        }
        if request["subtype"] == crate::background_sessions::CANCEL_LOOP_WAKEUP {
            let result = if busy {
                Ok(false)
            } else if let SessionResponse::LoopWakeup(result) = session(&request).await {
                result
            } else {
                Ok(false)
            };
            return value_control_response(
                writer,
                &id,
                result.map(|cancelled| json!({"cancelled_wakeup":cancelled})),
            );
        }
        if matches!(
            request["subtype"].as_str(),
            Some("set_model" | "get_context_usage" | "set_max_thinking_tokens")
        ) {
            return Box::pin(self.forward_to_session(writer, id, &request, session)).await;
        }
        match request["subtype"].as_str() {
            Some(
                "mcp_status" | "mcp_set_servers" | "mcp_reconnect" | "mcp_toggle" | "mcp_call"
                | "mcp_read_resource",
            ) => return self.respond_to_mcp(writer, id, request),
            Some("seed_read_state" | "read_file") if self.workspace.is_some() => {
                self.start_file_read(id, request);
                return Ok(());
            }
            _ => {}
        }
        self.respond_locally(writer, &id, &request)
    }

    async fn forward_to_session(
        &mut self,
        writer: &mut impl Write,
        id: String,
        request: &Value,
        session: &mut impl AsyncFnMut(&Value) -> SessionResponse,
    ) -> io::Result<()> {
        let response = if request["subtype"] == "set_model" {
            self.pump_model_hooks(writer, session(request)).await?
        } else {
            session(request).await
        };
        match response {
            SessionResponse::Model(result) => {
                if request["subtype"] == "set_model" && result.is_ok() {
                    self.pin_agent_model();
                }
                model_response(writer, &id, result)
            }
            SessionResponse::Ack(result) => empty_control_response(writer, &id, result),
            SessionResponse::Context(result) => value_control_response(writer, &id, result),
            SessionResponse::AppliedModel(_) => unreachable!("settings model response"),
            SessionResponse::LoopWakeup(_) => unreachable!("loop wakeup response"),
            SessionResponse::AttachedModelNotice(_) => unreachable!("attached model response"),
            SessionResponse::ModelPicker(_) => unreachable!("model picker response"),
            SessionResponse::CountContext(context) => {
                if self.operations.len() >= MAX_PENDING_OPERATIONS {
                    return value_control_response(writer, &id, Ok(context.fallback()));
                }
                self.operations
                    .spawn(async move { (id, Ok(Some(context.finish().await))) });
                Ok(())
            }
        }
    }

    fn respond_locally(
        &mut self,
        writer: &mut impl Write,
        id: &str,
        request: &Value,
    ) -> io::Result<()> {
        if request["subtype"] == "rewind_files" {
            let dry_run = match request.get("dry_run") {
                None => false,
                Some(Value::Bool(dry_run)) => *dry_run,
                _ => {
                    return file_rewind_response(
                        writer,
                        id,
                        Err("dry_run must be a boolean.".into()),
                        false,
                    );
                }
            };
            let result = self.rewind_files(request, dry_run);
            return file_rewind_response(writer, id, result, dry_run);
        }
        if request["subtype"] == "stop_task"
            && let Some(tasks) = &self.background
        {
            let result = request["task_id"]
                .as_str()
                .ok_or_else(|| "stop_task requires a task_id.".into())
                .and_then(|task_id| tasks.stop(task_id));
            return task_stop_response(writer, id, result);
        }
        if request["subtype"] == "set_permission_mode"
            && let Some(permissions) = &self.permissions
        {
            let mode = request["mode"]
                .as_str()
                .filter(|mode| *mode != "manual")
                .and_then(|mode| mode.parse().ok());
            let result = mode
                .ok_or((
                    "invalid_mode",
                    "must be one of acceptEdits, auto, bypassPermissions, default, dontAsk, plan",
                ))
                .and_then(|mode| {
                    permissions
                        .set(mode)
                        .map_err(|reason| ("mode_unavailable", reason))
                });
            return permission_mode_response(writer, id, result);
        }
        if request["subtype"] == "register_repo_root"
            && let Some(workspace) = &self.workspace
        {
            return match workspace.register(request) {
                Ok((directory, true)) => {
                    self.pending_reload =
                        Some((id.to_owned(), Reload::DirectoryRegistered(directory)));
                    Ok(())
                }
                Ok((directory, false)) => {
                    self.finish_repository_registration(writer, id, directory)
                }
                Err(error) => register_repo_root_response(writer, id, Err(error)),
            };
        }
        control_response(writer, id, request, &[])
    }
}
