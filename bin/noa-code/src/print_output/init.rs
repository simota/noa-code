use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::content::canonical_tool;
use super::{Format, Output, STREAM_CAPABILITIES};
use crate::providers::SdkConnectionInfo;

impl<W: Write> Output<W> {
    pub(crate) fn init(
        &mut self,
        cwd: &Path,
        model: &str,
        permissions: &str,
        tools: Vec<String>,
        streamed_input: bool,
        additional_directories: &[PathBuf],
    ) {
        self.prepare_init(
            cwd,
            model,
            permissions,
            tools,
            streamed_input,
            additional_directories,
        );
        self.emit_init();
    }

    pub(crate) fn set_connection_info(&mut self, connection: SdkConnectionInfo) {
        self.connection_info = connection;
    }

    pub(crate) fn prepare_init(
        &mut self,
        cwd: &Path,
        model: &str,
        permissions: &str,
        tools: Vec<String>,
        streamed_input: bool,
        additional_directories: &[PathBuf],
    ) {
        self.model = model.to_owned();
        let mut tools: Vec<_> = tools.iter().map(|name| canonical_tool(name)).collect();
        if streamed_input {
            tools.sort_unstable();
            tools.dedup();
        }
        let mut event = json!({
            "type": "system",
            "subtype": "init",
            "cwd": cwd.to_string_lossy(),
            "additional_directories": additional_directories.iter().map(|path| path.to_string_lossy()).collect::<Vec<_>>(),
            "model": model,
            "permissionMode": permissions,
            "output_style": self.output_style,
            "tools": tools,
            "mcp_servers": self.mcp_servers,
            "apiKeySource": self.connection_info.key_source.name(),
            "served_by_anthropic": self.connection_info.served_by_anthropic,
        });
        if let Some(original_cwd) = &self.original_cwd {
            event["original_cwd"] = json!(original_cwd);
        }
        if !self.flag_betas.is_empty() {
            event["betas"] = json!(self.flag_betas);
        }
        if !self.mcp_errors.is_empty() {
            event["mcp_server_errors"] = json!(self.mcp_errors);
        }
        if !self.mcp_commands.is_empty() {
            event["slash_commands"] = json!(self.mcp_commands);
        }
        if let Some(agent) = &self.agent {
            event["agent"] = json!(agent);
        }
        if !self.agents.is_empty() {
            event["agents"] = json!(self.agents);
        }
        if streamed_input {
            event["capabilities"] = json!(STREAM_CAPABILITIES);
        }
        if let Some(fast_mode) = &self.fast_mode_status {
            fast_mode.write_to(&mut event, model, false);
        }
        self.pending_init = Some(event);
    }

    pub(crate) fn set_init_inventory(
        &mut self,
        commands: &[String],
        skills: &[String],
        plugins: &[Value],
    ) {
        let init = self.pending_init.as_mut().expect("prepared SDK init");
        init["slash_commands"] = json!(commands);
        init["skills"] = json!(skills);
        init["plugins"] = json!(plugins);
    }

    pub(super) fn emit_init(&mut self) {
        if let Some(mut init) = self.pending_init.take() {
            if let Some(background) = &self.background_session {
                init["noa_time_format"] = json!(background.time_format.value());
            }
            self.write_event(init);
            self.flush_stream_events();
            if let Some(delivery) = &self.subagent_delivery {
                let mut delivery = delivery.lock().expect("subagent output");
                if let Some(events) = delivery.pending_init.take() {
                    for event in events {
                        delivery.write(event);
                    }
                }
            }
        }
    }

    pub(super) fn flush_stream_events(&mut self) {
        if self.format == Format::StreamJson {
            for event in std::mem::take(&mut self.buffered_events) {
                self.write_event(event);
            }
        }
    }

    pub(crate) fn set_mcp_servers(&mut self, servers: Vec<Value>, errors: Vec<Value>) {
        self.mcp_servers = servers;
        self.mcp_errors = errors;
    }

    pub(crate) fn set_mcp_commands(&mut self, commands: Vec<String>) {
        self.mcp_commands = commands;
    }

    pub(crate) fn set_agents(&mut self, agent: Option<String>, agents: Vec<String>) {
        self.agent = agent;
        self.agents = agents;
    }

    pub(crate) fn set_output_style(&mut self, style: String) {
        if let Some(init) = &mut self.pending_init {
            init["output_style"] = json!(style);
        }
        self.output_style = style;
    }
}
