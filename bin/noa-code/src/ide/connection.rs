use std::io;
use std::path::Path;
use std::sync::Arc;

use noa_code_core::Tool;
use noa_code_tools::mcp;

use super::{
    CLOSE_TAB, CONNECT_TIMEOUT, Candidate, Connected, DIAGNOSTICS, EXECUTE_CODE, EditorState,
    OPEN_DIFF, Session, Startup, candidates_with_validation, startup_connection, wire,
};

impl Session {
    pub(super) fn candidates(&self, cwd: &Path) -> io::Result<Vec<Candidate>> {
        let Some(config) = &self.config else {
            return Ok(Vec::new());
        };
        Ok(
            candidates_with_validation(&config.join("ide"), cwd, self.skip_valid_check)?
                .into_iter()
                .filter(|candidate| self.policy.allows_ide(candidate.port))
                .collect(),
        )
    }

    pub(crate) async fn auto_connect(&self, cwd: &Path, explicit: bool, interactive: bool) {
        let Some(startup) = Startup::from_environment(explicit, interactive, self.auto_connect_ide)
        else {
            return;
        };
        let Ok(candidates) = self.candidates(cwd) else {
            return;
        };
        if let Some(connection) =
            startup_connection(candidates, startup.preferred_port, |candidate| {
                self.connect(candidate, cwd)
            })
            .await
        {
            self.activate(connection);
        }
    }

    pub(super) fn activate(&self, connection: Connected) -> Option<String> {
        if !connection.state.channel()?.announce_connection() {
            return None;
        }
        let name = connection.name.clone();
        *self.active.write().expect("IDE connection") = Some(connection);
        Some(name)
    }

    pub(super) async fn connect(&self, candidate: Candidate, cwd: &Path) -> io::Result<Connected> {
        let state = Arc::new(EditorState::default());
        let connector = wire::Connector {
            host: self
                .host_override
                .clone()
                .unwrap_or_else(|| "127.0.0.1".into()),
            port: candidate.port,
            authorization: candidate.authorization,
            state: state.clone(),
            cwd: cwd.to_owned(),
            rules: self.rules.clone(),
        };
        let discovered = tokio::time::timeout(
            CONNECT_TIMEOUT,
            mcp::Discovered::open("ide", Box::new(connector), None),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "IDE connection timed out"))??;
        Ok(self.connected(candidate.name, candidate.port, state, discovered))
    }

    pub(super) fn connected(
        &self,
        name: String,
        port: u16,
        state: Arc<EditorState>,
        discovered: mcp::Discovered,
    ) -> Connected {
        let control = discovered.connection_control();
        let (open_diff, close_tab) = discovered
            .tool_status(&self.rules)
            .fold((false, false), |(open, close), (name, _)| {
                (open || name == OPEN_DIFF, close || name == CLOSE_TAB)
            });
        let mut diagnostics = None;
        let mut notebook = None;
        for tool in discovered.into_callable_tools(&self.rules, self.mode, self.approve) {
            if !tool.visible_to("model") {
                continue;
            }
            match tool.name() {
                DIAGNOSTICS => diagnostics = Some(tool),
                EXECUTE_CODE
                    if tool.spec().input_schema["properties"]["code"]["type"] == "string" =>
                {
                    notebook = Some(tool);
                }
                _ => {}
            }
        }
        Connected {
            name,
            port,
            state,
            control,
            diagnostics,
            notebook,
            open_diff,
            close_tab,
        }
    }

    pub(super) fn active_editor(&self) -> Option<(u16, String)> {
        self.active
            .read()
            .expect("IDE connection")
            .as_ref()
            .filter(|connection| connection.state.live())
            .map(|connection| (connection.port, connection.name.clone()))
    }
}
