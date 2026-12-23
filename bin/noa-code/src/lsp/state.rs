use std::path::PathBuf;

use super::{Source, timeout, wire};

#[derive(Default)]
pub(super) struct State {
    pub(super) connection: Option<wire::Connection>,
    attempts: u64,
    folder: Option<PathBuf>,
    project: Option<PathBuf>,
}

impl State {
    pub(super) async fn with_connection<T>(
        &mut self,
        document: &Source,
        run: impl AsyncFnOnce(&mut wire::Connection) -> Result<T, wire::Error>,
    ) -> Result<T, String> {
        let folder = &document.folder;
        let config = &document.config;
        if self.folder.as_ref() != Some(folder) || self.project.as_ref() != Some(&document.project)
        {
            let previous = self.connection.take();
            *self = State {
                folder: Some(folder.clone()),
                project: Some(document.project.clone()),
                ..State::default()
            };
            if let Some(connection) = previous {
                connection.shutdown(timeout(config.shutdown_timeout)).await;
            }
        }
        let mut connection = match self.connection.take() {
            Some(connection) => connection,
            None => {
                if self.attempts != 0
                    && (config.restart_on_crash == Some(false)
                        || config
                            .max_restarts
                            .is_some_and(|max| self.attempts > u64::from(max)))
                {
                    return Err(
                        "Language server stopped and has no remaining restart attempts".into(),
                    );
                }
                self.attempts += 1;
                tokio::time::timeout(
                    timeout(config.startup_timeout),
                    wire::Connection::start(config, folder),
                )
                .await
                .map_err(|_| "Language server initialization timed out")?
                .map_err(|error| format!("Cannot start language server: {error}"))?
            }
        };
        let result = tokio::time::timeout(timeout(config.request_timeout), run(&mut connection))
            .await
            .map_err(|_| "Language server request timed out")?;
        if !matches!(result, Err(wire::Error::Transport(_))) {
            self.connection = Some(connection);
        }
        result.map_err(|error| error.to_string())
    }
}
