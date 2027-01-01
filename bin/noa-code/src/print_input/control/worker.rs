use std::io::{self, Write};
use std::path::Path;

use serde_json::{Value, json};

use super::super::{SessionResponse, Stream};
use crate::print_output::{empty_control_response, value_control_response};
use crate::tui::RecallLimit;

impl Stream {
    pub(super) async fn respond_to_worker(
        &mut self,
        writer: &mut impl Write,
        id: &str,
        request: &Value,
        session: &mut impl AsyncFnMut(&Value) -> SessionResponse,
        busy: bool,
    ) -> io::Result<bool> {
        let subtype = &request["subtype"];
        if let Some(input) = &self.background_input
            && subtype == crate::background_sessions::idle::RETIRE_WORKER
        {
            let retiring = if !busy && self.can_idle_retire() {
                crate::background_sessions::idle::accept(input, id, &self.background_plugins)
            } else {
                Ok(false)
            };
            if matches!(retiring, Ok(true)) {
                self.ending = true;
            }
            value_control_response(
                writer,
                id,
                retiring
                    .map(|accepted| json!({"retiring":accepted}))
                    .map_err(|error| error.to_string()),
            )?;
        } else if subtype == crate::background_sessions::RECALL_QUEUE {
            self.recall_queued_input(
                writer,
                id,
                request["empty_editor"] == true,
                request["clipboard_references"] == true,
                RecallLimit::new(request["image_bytes"].as_u64().unwrap_or_default() as usize),
            )?;
        } else if subtype == crate::background_sessions::MODEL_PICKER {
            let result = match self.pump_model_hooks(writer, session(request)).await? {
                SessionResponse::ModelPicker(result) => result,
                _ => Err("The model picker is unavailable right now.".into()),
            };
            value_control_response(
                writer,
                id,
                result.map(crate::model_controls::ModelPickerReply::into_wire),
            )?;
        } else if subtype == crate::background_sessions::SESSION_STATUS {
            let result = match session(request).await {
                SessionResponse::Context(result) => result,
                _ => Err("The session status is unavailable right now.".into()),
            };
            value_control_response(writer, id, result)?;
        } else if subtype == crate::background_sessions::RESOLVE_FILE_LINK {
            let result = self.resolve_file_link(request);
            value_control_response(writer, id, result)?;
        } else if subtype == crate::background_sessions::KILL_AGENTS
            && let Some(tasks) = &self.background
        {
            let message = tasks.confirm_stop_agents(std::time::Instant::now());
            value_control_response(writer, id, Ok(json!({"message": message})))?;
        } else if subtype == crate::background_sessions::RENAME_SESSION {
            let result = match session(request).await {
                SessionResponse::Ack(result) => result,
                _ => Err("The session cannot be renamed right now.".into()),
            };
            empty_control_response(writer, id, result)?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn resolve_file_link(&self, request: &Value) -> Result<Value, String> {
        let workspace = self.workspace.as_ref().ok_or("Workspace unavailable.")?;
        let path = request["path"]
            .as_str()
            .filter(|path| !path.is_empty())
            .ok_or("Missing file link path.")?;
        let rules = self
            .pending_flag_permissions
            .as_deref()
            .map(|flags| workspace.rules.preview_flag_permissions(flags));
        let path = rules
            .as_ref()
            .unwrap_or(&workspace.rules)
            .resolve_workspace_path(&workspace.cwd, Path::new(path), &workspace.launch_roots)
            .map_err(|error| error.to_string())?;
        let path = path.to_str().ok_or("Unsupported file link path.")?;
        Ok(json!({"path":path}))
    }
}
