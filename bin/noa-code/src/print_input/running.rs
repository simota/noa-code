use std::future::Future;
use std::io::{self, Write};

use futures_util::stream::StreamExt;
use noa_code_agent::Interrupt;
use serde_json::{Value, json};

use super::background::{next_usage_report, write_background_report};
use super::model_switch::changes_model;
use super::next_input::{next_frame, next_operation, write_operation_response};
use super::sdk_host::next_observer_input;
use super::{Frame, MAX_FRAME_BYTES, QueuedInputs, SessionResponse, Stream, TurnQueue};
use crate::print_output::control_response;

impl Stream {
    pub(crate) async fn while_running<F: Future>(
        &mut self,
        work: F,
        interrupt: &Interrupt,
        writer: &mut impl Write,
        plugin_reload: Option<(&crate::PluginReload<'_>, bool)>,
        background_commands: bool,
        mut session: impl AsyncFnMut(&Value) -> SessionResponse,
    ) -> F::Output {
        tokio::pin!(work);
        let turn_queue = self.turn_queue.take();
        let goal_turn = self.goal_turn.take();
        let mut completed = None;
        loop {
            if let Some(result) = completed.take() {
                if !self.input_closed
                    && let Err(error) = self
                        .flush_observer_callbacks(writer)
                        .await
                        .and_then(|()| self.mcp_wire.flush(writer))
                {
                    self.stop_reading(error);
                }
                if self.ending {
                    self.close_input();
                }
                return result;
            }
            if !self.input_closed
                && let Err(error) = self.flush_observer_callbacks(writer).await
            {
                self.abandon_input(error, interrupt);
                return work.await;
            }
            let mcp_change = self.mcp.inventory_changed();
            if !self.ending
                && !self.input_closed
                && let Err(error) = self.publish_command_changes(writer)
            {
                self.abandon_input(error, interrupt);
                return work.await;
            }
            let read_frames = (!self.input_closed || !self.deferred_model_frames.is_empty())
                && !self.ending
                && (self.inputs.lock().expect("queued inputs").bytes <= MAX_FRAME_BYTES
                    || self.mcp_wire.waiting());
            let skill_change = self.skill_catalog_changed();
            tokio::select! {
                biased;
                result = &mut work => completed = Some(result),
                Some(input) = next_observer_input(&mut self.observer_input) => self.queue_observer_callbacks(input),
                Some(()) = self.observer_callbacks.next() => {},
                Some(result) = next_operation(&mut self.operations, &mut self.file_reads) => {
                    if let Err(error) = write_operation_response(writer, result) {
                        self.abandon_input(error, interrupt);
                        return work.await;
                    }
                }
                Some(report) = next_usage_report(&mut self.usage_reports, &mut self.usage_limits) => {
                    if let Err(error) = write_background_report(writer, crate::background_sessions::USAGE_REPORT, &report) {
                        self.abandon_input(error, interrupt);
                        return work.await;
                    }
                }
                Some(result) = self.sdk_discovery.join_next() => {
                    if let Err(error) = result {
                        self.abandon_input(io::Error::other(error), interrupt);
                        return work.await;
                    }
                }
                _ = mcp_change, if self.command_catalog.is_some() && !self.input_closed => {},
                _ = skill_change, if self.command_catalog.is_some() && !self.input_closed => {},
                Some(outbound) = self.mcp_wire.outbound(), if !self.input_closed => {
                    if let Err(error) = self.mcp_wire.write(writer, outbound) {
                        self.abandon_input(error, interrupt);
                        return work.await;
                    }
                }
                frame = next_frame(&mut self.frames, &mut self.deferred_model_frames, &mut self.deferred_model_bytes), if read_frames => {
                    match frame {
                        Some(Ok(Frame::User(input)))
                            if input.bound_command.is_some() && self.bound_command(&input).is_none() => {}
                        Some(Ok(Frame::User(input)))
                            if goal_turn.is_some()
                                && input.blocks.is_empty()
                                && matches!(crate::goal::command(&input.text), Some(crate::goal::Command::Status)) =>
                        {
                            let control = goal_turn.as_ref().expect("worker goal controls");
                            if let Err(error) = crate::print_output::write_line(writer, &crate::goal::notice(control.status())) {
                                self.abandon_input(error, interrupt);
                                return work.await;
                            }
                        }
                        Some(Ok(Frame::User(input)))
                            if input.bound_command.is_none()
                                && input.content.is_string()
                                && goal_turn.as_ref().is_some_and(|control| control.accept_clear(&input.text)) => {}
                        Some(Ok(Frame::User(input)))
                            if background_commands && self.background_input.is_some()
                                && input.content.is_string()
                                && crate::model_controls::Command::parse(&input.text)
                                    .is_some_and(crate::model_controls::Command::attached) =>
                        {
                            let request = json!({
                                "subtype": crate::background_sessions::MODEL_CONTROL,
                                "command": input.text,
                            });
                            let response = crate::model_controls::drive_turn_during_model_switch(
                                work.as_mut(), &mut completed, self.pump_model_hooks(writer, session(&request)),
                            ).await;
                            let SessionResponse::AttachedModelNotice(message) = (match response {
                                Ok(response) => response,
                                Err(error) => {
                                    self.abandon_input(error, interrupt);
                                    return match completed { Some(result) => result, None => work.await };
                                }
                            }) else {
                                unreachable!("attached model command response");
                            };
                            if let Err(error) = crate::print_output::write_line(writer, &json!({
                                "type": "system",
                                "subtype": crate::background_sessions::MODEL_CONTROL,
                                "message": message,
                            })) {
                                self.abandon_input(error, interrupt);
                                return match completed { Some(result) => result, None => work.await };
                            }
                        }
                        Some(Ok(Frame::User(input))) => {
                            match self.local_background_report(&input, writer, &mut session, true).await {
                                Ok(true) => continue,
                                Ok(false) => {}
                                Err(error) => {
                                    self.abandon_input(error, interrupt);
                                    return work.await;
                                }
                            }
                            let send_now = self.background_input.is_some() && input.send_now && input.bound_command.is_none();
                            if let Err(error) = self.queue_input(input) {
                                self.abandon_input(error, interrupt);
                                return work.await;
                            }
                            if let Some(control) = &goal_turn {
                                control.input_queued();
                            }
                            if send_now {
                                self.send_now(turn_queue.as_ref(), interrupt);
                            }
                        }
                        Some(Ok(Frame::HostResponse { id, response })) => self.mcp_wire.receive(&id, response),
                        Some(Ok(Frame::Control { id, request })) => {
                            let interrupts = request["subtype"] == "interrupt";
                            let response = if interrupts {
                                self.interrupt_response(writer, &id, &request, turn_queue.as_ref(), interrupt)
                            } else {
                                let switching = changes_model(&request);
                                let response = self.respond(writer, id, request, &mut session, true);
                                let response = if switching {
                                    crate::model_controls::drive_turn_during_model_switch(
                                        work.as_mut(), &mut completed, response,
                                    ).await
                                } else {
                                    response.await
                                };
                                if response.is_ok() && self.pending_reload.is_some()
                                    && let Some((reload, has_history)) = plugin_reload
                                {
                                    Box::pin(self.apply_reload(reload, has_history, writer)).await.map(|_| ())
                                } else {
                                    response
                                }
                            };
                            if self.ending {
                                interrupt.request();
                            }
                            if let Err(error) = response {
                                self.abandon_input(error, interrupt);
                                return match completed { Some(result) => result, None => work.await };
                            }
                        }
                        Some(Err(error)) => {
                            self.stop_reading(error);
                        }
                        None => self.close_input(),
                    }
                }
            }
        }
    }

    fn interrupt_response(
        &self,
        writer: &mut impl Write,
        id: &str,
        request: &Value,
        turn_queue: Option<&TurnQueue>,
        interrupt: &Interrupt,
    ) -> io::Result<()> {
        if self.background_input.is_none() || request["noa_queued_only"] != true {
            interrupt.request();
        } else if !self
            .inputs
            .lock()
            .expect("queued inputs")
            .entries
            .is_empty()
        {
            self.send_now(
                turn_queue.filter(|_| request["cancel_queued"] != true),
                interrupt,
            );
        }
        let mut inputs = self.inputs.lock().expect("queued inputs");
        let queued = inputs
            .entries
            .iter()
            .filter_map(|input| input.uuid.as_deref())
            .collect::<Vec<_>>();
        let response = control_response(writer, id, request, &queued);
        if request["cancel_queued"] == true {
            *inputs = QueuedInputs::default();
        }
        response
    }

    fn stop_reading(&mut self, error: io::Error) {
        self.read_error = Some(error);
        self.close_input();
    }

    fn abandon_input(&mut self, error: io::Error, interrupt: &Interrupt) {
        self.stop_reading(error);
        interrupt.request();
    }
}
