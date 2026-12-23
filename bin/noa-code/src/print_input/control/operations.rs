use std::io::{self, Write};
use std::sync::Arc;

use serde_json::Value;

use super::super::{MAX_PENDING_OPERATIONS, Stream};
use crate::print_output::{empty_control_response, value_control_response};

impl Stream {
    pub(super) fn respond_to_mcp(
        &mut self,
        writer: &mut impl Write,
        id: String,
        request: Value,
    ) -> io::Result<()> {
        if request["subtype"] == "mcp_status" {
            return value_control_response(writer, &id, Ok(self.mcp.status()));
        }
        if request["subtype"] == "mcp_set_servers" {
            if self.launch.safe {
                return value_control_response(
                    writer,
                    &id,
                    Err("MCP servers are disabled in safe mode".into()),
                );
            }
            if self.operations.len() >= MAX_PENDING_OPERATIONS {
                return value_control_response(
                    writer,
                    &id,
                    Err("Too many pending MCP requests".into()),
                );
            }
            return match self.mcp.begin_set_servers(&request) {
                Ok(mut changes) => {
                    self.discover_sdk(changes.take_sdk_attempts());
                    self.operations
                        .spawn(async move { (id, Ok(Some(changes.finish().await))) });
                    Ok(())
                }
                Err(error) => value_control_response(writer, &id, Err(error)),
            };
        }
        if matches!(
            request["subtype"].as_str(),
            Some("mcp_reconnect" | "mcp_toggle")
        ) {
            return match self
                .mcp
                .begin_connection_change(&request, self.operations.len() < MAX_PENDING_OPERATIONS)
            {
                Ok(Some(attempt)) => {
                    self.operations
                        .spawn(async move { (id, attempt.finish().await.map(|()| None)) });
                    Ok(())
                }
                Ok(None) => empty_control_response(writer, &id, Ok(())),
                Err(error) => empty_control_response(writer, &id, Err(error)),
            };
        }
        if self.operations.len() >= MAX_PENDING_OPERATIONS {
            return value_control_response(
                writer,
                &id,
                Err("Too many pending MCP requests".into()),
            );
        }
        let tool_call = request["subtype"] == "mcp_call";
        let mcp = self.mcp.clone();
        self.operations.spawn(async move {
            let result = if tool_call {
                mcp.call_tool(&request).await
            } else {
                mcp.read_resource(&request).await
            };
            (id, result.map(Some))
        });
        Ok(())
    }

    pub(super) fn start_file_read(&mut self, id: String, request: Value) {
        let seed = request["subtype"] == "seed_read_state";
        let workspace = self.workspace.as_ref().expect("file read workspace");
        let cwd = workspace.cwd.clone();
        let rules = self.pending_flag_permissions.as_deref().map_or_else(
            || workspace.rules.clone(),
            |flags| Arc::new(workspace.rules.preview_flag_permissions(flags)),
        );
        let launch_roots = workspace.launch_roots.clone();
        let slots = self.file_read_slots.clone();
        let state = self.file_read_state.clone();
        let generation = state.generation();
        self.file_reads.spawn(async move {
            let slot = slots
                .acquire_owned()
                .await
                .expect("file read slots stay open");
            let result = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                if seed {
                    crate::sdk_file::seed(
                        &state,
                        generation,
                        &cwd,
                        &rules,
                        &launch_roots,
                        &request,
                    );
                    Ok(None)
                } else {
                    crate::sdk_file::read(&cwd, &rules, &launch_roots, &request).map(Some)
                }
            })
            .await
            .map_err(|error| format!("file read failed: {error}"))
            .and_then(|result| result);
            (id, result)
        });
    }
}
