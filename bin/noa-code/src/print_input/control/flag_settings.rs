use std::io::{self, Write};

use serde_json::{Value, json};

use super::super::{SessionResponse, Stream};
use crate::print_output::{empty_control_response, model_response};
use crate::settings::sdk::{FlagPatch, compile_flag_permissions};

impl Stream {
    pub(super) async fn apply_flag_settings(
        &mut self,
        writer: &mut impl Write,
        id: &str,
        mut request: Value,
        session: &mut impl AsyncFnMut(&Value) -> SessionResponse,
        busy: bool,
    ) -> io::Result<()> {
        if self.launch.safe
            && let Some(settings) = request.get_mut("settings").and_then(Value::as_object_mut)
        {
            settings.remove("hooks");
            settings.remove("agent");
        }
        let flags = match FlagPatch::parse(&request) {
            Ok(flags) => flags,
            Err(error) => return empty_control_response(writer, id, Err(error)),
        };
        let hooks = flags.hooks();
        if hooks.is_some() && self.workspace.is_none() {
            return empty_control_response(
                writer,
                id,
                Err("apply_flag_settings: workspace settings are unavailable".into()),
            );
        }
        let permissions = flags
            .permissions()
            .map(|value| {
                let workspace = self
                    .workspace
                    .as_ref()
                    .ok_or("apply_flag_settings: workspace settings are unavailable")?;
                compile_flag_permissions(&workspace.cwd, value)
            })
            .transpose();
        let permissions = match permissions {
            Ok(permissions) => permissions,
            Err(error) => return empty_control_response(writer, id, Err(error)),
        };
        let explicit_model = flags.model().is_some();
        let mut agent = match flags
            .agent()
            .map(|agent| self.prepare_agent_change(agent, explicit_model))
            .transpose()
        {
            Ok(agent) => agent,
            Err(error) => return empty_control_response(writer, id, Err(error)),
        };
        let agent_model = agent.as_mut().and_then(|agent| {
            if busy {
                agent.model.clone()
            } else {
                agent.model.take()
            }
        });
        if let Some(model) = agent_model.as_ref().filter(|_| busy) {
            match session(&json!({"subtype":"validate_agent_model","model":model})).await {
                SessionResponse::Model(Ok(resolved)) => {
                    agent.as_mut().expect("pending agent model").reported_model = Some(resolved);
                }
                SessionResponse::Model(Err(error)) => {
                    return model_response(writer, id, Err(error));
                }
                SessionResponse::Ack(Err(error)) => {
                    return empty_control_response(writer, id, Err(error));
                }
                _ => unreachable!("SDK agent model validation"),
            }
        }
        if explicit_model
            || flags.effort().is_some()
            || flags.fast_mode().is_some()
            || flags.ultracode().is_some()
            || agent_model.is_some() && !busy
        {
            let mut model_request = request.clone();
            if let Some(model) = agent_model.filter(|_| !busy) {
                model_request["settings"]["model"] = Value::String(model);
            }
            match self
                .pump_model_hooks(writer, session(&model_request))
                .await?
            {
                SessionResponse::Model(Ok(_)) => {}
                SessionResponse::Model(Err(error)) if error.code == "blocked_by_hook" => {
                    return empty_control_response(writer, id, Err(error.message));
                }
                SessionResponse::Model(Err(error)) => {
                    return model_response(writer, id, Err(error));
                }
                SessionResponse::Ack(Err(error)) => {
                    return empty_control_response(writer, id, Err(error));
                }
                _ => unreachable!("SDK flag model response"),
            }
        }
        if explicit_model {
            self.pin_agent_model();
        }
        flags.merge_into(&mut self.flag_overrides);
        if let Some(permissions) = permissions {
            self.pending_flag_permissions = Some(Box::new(permissions));
        }
        if let Some(hooks) = hooks {
            self.pending_flag_hooks = Some(hooks.clone());
        }
        if let Some(agent) = agent {
            self.pending_agent = Some(Box::new(agent));
        }
        if !busy {
            self.apply_pending_turn_flags(session).await?;
        }
        empty_control_response(writer, id, Ok(()))
    }
}
