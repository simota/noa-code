use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::Stream;
use crate::background_tasks::Tasks;
use crate::print_output::value_control_response;
use crate::settings::sdk::AppliedModel;

const INVALID_PLUGIN_SOURCES: &str = r#"reload_plugins add_plugins must be a list of { type: "local", path } entries with absolute paths"#;

pub(super) enum Reload {
    Plugins(PluginReloadRequest),
    DirectoryRegistered(PathBuf),
    OutputStyles,
    ReadSettings(Option<AppliedModel>),
    UpdateSettings(Value, Option<AppliedModel>),
}

#[derive(Clone)]
pub(crate) struct PluginSource {
    pub(crate) path: PathBuf,
    pub(crate) skip_mcp: bool,
}

pub(crate) struct PluginReloadRequest {
    pub(crate) add: Vec<PluginSource>,
    pub(crate) hold_on_cache_impact: bool,
}

impl PluginReloadRequest {
    fn parse(request: &Value) -> Result<Self, String> {
        let add = &request["add_plugins"];
        let add = if add.is_null() {
            Vec::new()
        } else {
            add.as_array()
                .ok_or(INVALID_PLUGIN_SOURCES)?
                .iter()
                .map(|entry| {
                    let path = entry["path"]
                        .as_str()
                        .map(Path::new)
                        .filter(|path| entry["type"] == "local" && path.is_absolute())
                        .ok_or(INVALID_PLUGIN_SOURCES)?;
                    Ok(PluginSource {
                        path: path.to_owned(),
                        skip_mcp: entry["skipMcpDiscovery"] == true
                            || entry["skip_mcp_discovery"] == true,
                    })
                })
                .collect::<Result<Vec<_>, &str>>()?
        };
        Ok(Self {
            add,
            hold_on_cache_impact: request["hold_on_cache_impact"] == true,
        })
    }
}

impl Stream {
    pub(crate) async fn apply_reload(
        &mut self,
        reload: &crate::PluginReload<'_>,
        has_history: bool,
        writer: &mut impl Write,
    ) -> io::Result<bool> {
        let Some((id, operation)) = self.pending_reload.take() else {
            return Ok(false);
        };
        match operation {
            Reload::Plugins(request) => {
                let result = Box::pin(reload.sdk_reload(request, has_history, &self.mcp)).await;
                value_control_response(writer, &id, result)?;
            }
            Reload::DirectoryRegistered(directory) => {
                Box::pin(reload.reload_after_registration()).await;
                self.finish_repository_registration(writer, &id, directory)?;
            }
            Reload::OutputStyles => {
                reload.styles.reload_custom();
                value_control_response(
                    writer,
                    &id,
                    Ok(json!({"available_output_styles":reload.styles.snapshot().1})),
                )?;
            }
            Reload::ReadSettings(model) => {
                value_control_response(
                    writer,
                    &id,
                    reload
                        .sdk_settings()
                        .report(model.as_ref(), &self.flag_overrides),
                )?;
            }
            Reload::UpdateSettings(request, model) => {
                match reload.update_sdk_settings(&request, model.as_ref()) {
                    Ok(()) => {
                        value_control_response(writer, &id, Ok(json!({})))?;
                    }
                    Err(error) => {
                        if let Some(code) = error.code {
                            crate::print_output::write_line(
                                writer,
                                &json!({"type":"control_response","response":{
                                    "subtype":"error","request_id":id,"error":error.message,"error_code":code
                                }}),
                            )?;
                        } else {
                            value_control_response(writer, &id, Err(error.message))?;
                        }
                    }
                }
            }
        }
        Ok(true)
    }

    pub(super) fn plugin_reload_request(
        &self,
        writer: &mut impl Write,
        id: &str,
        request: &Value,
        busy: bool,
    ) -> io::Result<Option<PluginReloadRequest>> {
        if request["refuse_if_busy"] == true
            && (busy
                || !self
                    .inputs
                    .lock()
                    .expect("queued inputs")
                    .entries
                    .is_empty()
                || self
                    .background
                    .as_ref()
                    .is_some_and(Tasks::has_running_tasks))
        {
            crate::print_output::write_line(
                writer,
                &json!({"type":"control_response","response":{
                "subtype":"error","request_id":id,"error_code":"reload_plugins_busy",
                "error":"The session is busy, so plugins were not reloaded. Ask again once it is idle."}}),
            )?;
            return Ok(None);
        }
        match PluginReloadRequest::parse(request) {
            Ok(reload) => Ok(Some(reload)),
            Err(error) => {
                value_control_response(writer, id, Err(error))?;
                Ok(None)
            }
        }
    }
}
