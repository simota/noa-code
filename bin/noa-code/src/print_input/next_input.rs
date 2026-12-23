use std::collections::VecDeque;
use std::io::{self, Write};

use futures_util::stream::StreamExt;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::{JoinError, JoinSet};

use super::background::{next_usage_report, write_background_report};
use super::model_switch::changes_model;
use super::sdk_host::next_observer_input;
use super::{ControlResult, Frame, SessionResponse, Stream, UserInput};
use crate::print_output::{empty_control_response, value_control_response};

impl Stream {
    pub(crate) async fn next_turn(
        &mut self,
        writer: &mut impl Write,
        session: impl AsyncFnMut(&Value) -> SessionResponse,
    ) -> io::Result<Option<UserInput>> {
        self.next_input(writer, session, None, false).await
    }

    pub(crate) fn set_prompt_suggestion(&mut self, work: crate::prompt_suggestions::Work) {
        self.prompt_suggestion = Some(work);
    }

    pub(crate) async fn next_input(
        &mut self,
        writer: &mut impl Write,
        mut session: impl AsyncFnMut(&Value) -> SessionResponse,
        launch: Option<(crate::sdk_hooks::StartSource, bool)>,
        wake_for_peers: bool,
    ) -> io::Result<Option<UserInput>> {
        loop {
            if self.initialized && !self.input_closed {
                self.flush_observer_callbacks(writer).await?;
            }
            if self.ending {
                self.prompt_suggestion = None;
                self.close_input();
                return Ok(None);
            }
            self.apply_pending_turn_flags(&mut session).await?;
            if let Some((id, request)) = self.pending_model_switch.clone() {
                self.prompt_suggestion = None;
                let response = self.respond(writer, id, request, &mut session, false).await;
                self.pending_model_switch = None;
                response?;
            }
            if self.pending_reload.is_some() {
                self.prompt_suggestion = None;
                return Ok(None);
            }
            let mcp_change = self.mcp.inventory_changed();
            self.publish_command_changes(writer)?;
            let skill_change = self.skill_catalog_changed();
            if self.sdk_discovery.is_empty() {
                if launch.is_some_and(|(source, commands)| {
                    self.hooks.needs_session_start(source) || commands && self.initialized
                }) {
                    return Ok(None);
                }
                let queued = self.inputs.lock().expect("queued inputs").pop_front();
                if let Some(input) = queued {
                    self.prompt_suggestion = None;
                    if let Some(input) = self.resolve_bound_input(input)
                        && !self
                            .local_background_report(&input, writer, &mut session, false)
                            .await?
                    {
                        return Ok(Some(input));
                    }
                    continue;
                }
                if let Some(error) = self.read_error.take() {
                    return Err(error);
                }
            }
            tokio::select! {
                biased;
                Some(result) = next_operation(&mut self.operations, &mut self.file_reads) => write_operation_response(writer, result)?,
                Some(report) = next_usage_report(&mut self.usage_reports, &mut self.usage_limits) => write_background_report(writer, crate::background_sessions::USAGE_REPORT, &report)?,
                Some(input) = next_observer_input(&mut self.observer_input), if self.initialized => self.queue_observer_callbacks(input),
                Some(()) = self.observer_callbacks.next() => {},
                Some(result) = self.sdk_discovery.join_next() => result.map_err(io::Error::other)?,
                _ = mcp_change, if self.command_catalog.is_some() && !self.input_closed => {},
                _ = skill_change, if self.command_catalog.is_some() && !self.input_closed => {},
                Some(outbound) = self.mcp_wire.outbound(), if !self.input_closed => self.mcp_wire.write(writer, outbound)?,
                frame = next_frame(&mut self.frames, &mut self.deferred_model_frames, &mut self.deferred_model_bytes), if !self.input_closed || !self.deferred_model_frames.is_empty() => match frame {
                    Some(frame) => match frame? {
                        Frame::User(input) if self.sdk_discovery.is_empty() => {
                            self.prompt_suggestion = None;
                            if let Some(input) = self.resolve_bound_input(input)
                                && !self.local_background_report(&input, writer, &mut session, false).await?
                            {
                                return Ok(Some(input));
                            }
                        }
                        Frame::User(input) => {
                            self.prompt_suggestion = None;
                            self.queue_input(input)?;
                        }
                        Frame::Control { id, request } if changes_model(&request) => {
                            self.pending_model_switch = Some((id, request));
                        }
                        Frame::Control { id, request } => {
                            if matches!(request["subtype"].as_str(), Some("interrupt" | "end_session" | "set_permission_mode")) {
                                self.prompt_suggestion = None;
                            }
                            self.respond(writer, id, request, &mut session, false).await?;
                        }
                        Frame::HostResponse { id, response } => self.mcp_wire.receive(&id, response),
                    },
                    None => self.close_input(),
                },
                _ = crate::peer_messaging::wait_for_events(self.mcp.peers.as_deref()),
                    if wake_for_peers && !self.input_closed && self.sdk_discovery.is_empty() => return Ok(None),
                result = next_prompt_suggestion(&mut self.prompt_suggestion), if self.prompt_suggestion.is_some() => {
                    self.prompt_suggestion = None;
                    if let Some(event) = result? {
                        crate::print_output::write_line(writer, &event)?;
                    }
                },
                else => return Ok(None),
            }
        }
    }
}

async fn next_prompt_suggestion(
    suggestion: &mut Option<crate::prompt_suggestions::Work>,
) -> io::Result<Option<Value>> {
    match suggestion {
        Some(suggestion) => suggestion.await,
        None => std::future::pending().await,
    }
}

pub(super) async fn next_frame(
    frames: &mut mpsc::Receiver<io::Result<Frame>>,
    deferred: &mut VecDeque<(Frame, usize)>,
    deferred_bytes: &mut usize,
) -> Option<io::Result<Frame>> {
    if let Some((frame, bytes)) = deferred.pop_front() {
        *deferred_bytes -= bytes;
        return Some(Ok(frame));
    }
    frames.recv().await
}

pub(super) async fn next_operation(
    operations: &mut JoinSet<ControlResult>,
    file_reads: &mut JoinSet<ControlResult>,
) -> Option<Result<ControlResult, JoinError>> {
    tokio::select! {
        Some(result) = operations.join_next() => Some(result),
        Some(result) = file_reads.join_next() => Some(result),
        else => None,
    }
}

pub(super) fn write_operation_response(
    writer: &mut impl Write,
    result: Result<ControlResult, JoinError>,
) -> io::Result<()> {
    let (id, result) = result.map_err(io::Error::other)?;
    match result {
        Ok(Some(value)) => value_control_response(writer, &id, Ok(value)),
        result => empty_control_response(writer, &id, result.map(|_| ())),
    }
}
