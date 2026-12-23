use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tokio::task::JoinHandle;

use super::{SessionResponse, Stream, UserInput};
use crate::background_tasks::Tasks;

impl Stream {
    pub(crate) fn configure_background_tasks(&mut self, tasks: Tasks) {
        self.background = Some(tasks);
    }

    pub(crate) fn configure_background_plugins(
        &mut self,
        roots: &[PathBuf],
        archives: &[crate::plugins::archives::Archive],
    ) {
        if self.background_input.is_some() {
            self.background_plugins = crate::background_sessions::plugins::loaded(roots, archives);
        }
    }

    pub(super) fn can_idle_retire(&self) -> bool {
        self.background.as_ref().is_some_and(Tasks::can_idle_retire)
            && self
                .inputs
                .lock()
                .expect("queued inputs")
                .entries
                .is_empty()
            && self.deferred_model_frames.is_empty()
            && self.sdk_discovery.is_empty()
            && self.operations.is_empty()
            && self.file_reads.is_empty()
            && self.usage_reports.is_empty()
            && self.usage_limits.is_none()
            && self.observer_callbacks.is_empty()
            && !self
                .mcp
                .peers
                .as_deref()
                .is_some_and(crate::peer_messaging::Session::has_held_messages)
    }

    pub(crate) fn with_background_approvals(mut self, input: Option<&Path>) -> Self {
        self.background_input = input.map(Path::to_path_buf);
        self.mcp_wire
            .set_background_approvals(input.and_then(Path::parent).map(Path::to_path_buf));
        self
    }

    pub(crate) fn bind_recall_recorder(&mut self, journal: &noa_code_agent::SessionJournal) {
        if self.background_input.is_some() {
            self.recall_recorder = Some(Box::new(journal.recall_draft_recorder()));
        }
    }

    pub(crate) fn bind_usage_report(
        &mut self,
        background_id: Option<&str>,
        connection: (&str, Option<&crate::providers::Api>),
        journal: Option<&noa_code_agent::SessionJournal>,
        pricing: &crate::usage_view::Pricing,
        cache_ttl: noa_code_anthropic::CacheTtl,
    ) {
        self.live_usage = background_id.map(|id| {
            crate::usage_view::LiveReport::new(id, connection, journal, pricing, cache_ttl)
        });
    }

    pub(super) async fn local_background_report(
        &mut self,
        input: &UserInput,
        writer: &mut impl Write,
        session: &mut impl AsyncFnMut(&Value) -> SessionResponse,
        working: bool,
    ) -> io::Result<bool> {
        let Some(usage) = self
            .live_usage
            .as_ref()
            .filter(|_| input.content.is_string())
        else {
            return Ok(false);
        };
        if let Some(command) =
            crate::usage_view::command(&input.text).filter(|&command| working || command == "stats")
        {
            if !self
                .usage_reports
                .iter()
                .any(|(pending, _)| *pending == command)
            {
                let usage = usage.clone();
                let account = if command == "usage" {
                    let account = usage.cached_account();
                    if self.usage_limits.is_none() {
                        self.usage_limits = usage.refresh_account(account.clone());
                    }
                    account
                } else {
                    String::new()
                };
                self.usage_reports.push_back((
                    command,
                    tokio::task::spawn_blocking(move || usage.render(command, &account)),
                ));
            }
            return Ok(true);
        }
        if input.text.trim() == "/status" {
            let request = json!({"subtype": crate::background_sessions::SESSION_STATUS});
            let report = match session(&request).await {
                SessionResponse::Context(Ok(report)) => report["report"]
                    .as_str()
                    .expect("session status text")
                    .to_owned(),
                SessionResponse::Context(Err(error)) | SessionResponse::Ack(Err(error)) => error,
                _ => unreachable!("attached status response"),
            };
            write_background_report(writer, crate::background_sessions::SESSION_STATUS, &report)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn configure_goal_turn(&mut self, control: Option<crate::goal::TurnControl>) {
        self.goal_turn = control.filter(|_| self.background_input.is_some());
    }
}

pub(super) async fn next_usage_report(
    pending: &mut VecDeque<(&'static str, JoinHandle<String>)>,
    limits: &mut Option<JoinHandle<String>>,
) -> Option<String> {
    let report = if let Some((_, session)) = pending.front_mut() {
        let report = session.await;
        pending.pop_front();
        report
    } else {
        let report = limits.as_mut()?.await;
        *limits = None;
        report
    };
    Some(report.unwrap_or_else(|error| format!("Cannot read session usage: {error}")))
}

pub(super) fn write_background_report(
    writer: &mut impl Write,
    subtype: &str,
    report: &str,
) -> io::Result<()> {
    if report.is_empty() {
        return Ok(());
    }
    crate::print_output::write_line(
        writer,
        &json!({
            "type": "system",
            "subtype": subtype,
            "message": report,
        }),
    )
}
