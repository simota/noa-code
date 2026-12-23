use std::io::{self, Write};

use serde_json::Value;

use super::super::{SessionResponse, Stream};
use crate::print_output::{initialize_response, value_control_response};
use crate::sdk_hooks::Hooks;

impl Stream {
    pub(super) async fn initialize(
        &mut self,
        writer: &mut impl Write,
        id: &str,
        request: &Value,
        session: &mut impl AsyncFnMut(&Value) -> SessionResponse,
    ) -> io::Result<()> {
        let hooks = if !request["hooks"].is_null() {
            match Hooks::parse(&request["hooks"]) {
                Ok(hooks) => (!self.launch.bare && !self.launch.safe).then_some(hooks),
                Err(error) => return value_control_response(writer, id, Err(error)),
            }
        } else {
            None
        };
        if !self.launch.safe
            && let Some(names) = request["sdkMcpServers"].as_array()
        {
            match self.mcp.register_sdk(names) {
                Ok(attempts) => self.discover_sdk(attempts),
                Err(error) => return value_control_response(writer, id, Err(error)),
            }
        }
        let hooks_applied = hooks.is_some();
        if let Some(hooks) = hooks {
            self.hooks = hooks;
            if let Some(workspace) = &self.workspace {
                workspace.directories.set_sdk_config_change(
                    &self.hooks,
                    &self.mcp_host,
                    &workspace.context,
                );
                workspace
                    .directories
                    .set_sdk_model_switch(self.hooks.model_switch(&self.mcp_host));
            }
        }
        self.initialized = true;
        let applied = if self.command_catalog.is_some()
            && let SessionResponse::AppliedModel(model) = session(request).await
        {
            model
        } else {
            None
        };
        let (commands, agents) =
            self.command_catalog
                .as_mut()
                .map_or((&[][..], Vec::new()), |catalog| {
                    catalog.refresh_skills();
                    catalog.published = catalog.commands(&self.mcp);
                    (
                        catalog.published.as_slice(),
                        catalog.agents.catalog.sdk_agents(),
                    )
                });
        let styles = self.output_styles.as_ref().map_or_else(
            || ("default".into(), vec!["default".into()]),
            crate::output_styles::Catalog::snapshot,
        );
        initialize_response(
            writer,
            id,
            hooks_applied,
            &styles,
            commands,
            &agents,
            applied.as_ref(),
        )?;
        if self.background_input.is_none() {
            self.mcp_host
                .configure_elicitation(self.hooks.elicitation.clone());
        }
        Ok(())
    }
}
