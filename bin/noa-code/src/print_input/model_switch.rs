use std::future::Future;
use std::io::{self, Write};

use serde_json::Value;

use super::{Frame, MAX_FRAME_BYTES, Stream};

pub(super) fn changes_model(request: &Value) -> bool {
    matches!(
        request["subtype"].as_str(),
        Some("set_model" | "apply_flag_settings" | crate::background_sessions::MODEL_PICKER)
    )
}

pub(crate) fn drive_model_command<'a, T>(
    stream: Option<&'a mut Stream>,
    work: impl Future<Output = T> + 'a,
) -> futures_util::future::LocalBoxFuture<'a, io::Result<T>> {
    Box::pin(async move {
        match stream {
            Some(stream) => stream.pump_model_hooks(&mut io::stdout(), work).await,
            None => Ok(work.await),
        }
    })
}

pub(crate) fn settings_request_needs_model(request: &Value) -> bool {
    matches!(
        request["subtype"].as_str(),
        Some("get_settings" | "initialize")
    ) || request["subtype"] == "update_settings" && request["source"] == "userSettings"
}

impl Stream {
    pub(crate) fn pump_model_hooks<'a, T>(
        &'a mut self,
        writer: &'a mut impl Write,
        work: impl Future<Output = T> + 'a,
    ) -> futures_util::future::LocalBoxFuture<'a, io::Result<T>> {
        Box::pin(async move {
            tokio::pin!(work);
            loop {
                if self.input_closed {
                    return Ok(work.await);
                }
                tokio::select! {
                    biased;
                    result = &mut work => return Ok(result),
                    Some(outbound) = self.mcp_wire.outbound() => self.mcp_wire.write(writer, outbound)?,
                    frame = self.frames.recv() => match frame.transpose()? {
                        Some(Frame::HostResponse { id, response }) => self.mcp_wire.receive(&id, response),
                        Some(mut frame) => {
                            let bytes = match &mut frame {
                                Frame::User(input) => {
                                    input.bytes += input.ide_selection.submit(self.ide.as_ref());
                                    input.bytes
                                }
                                Frame::Control { id, request } => id.len() + request.to_string().len(),
                                Frame::HostResponse { .. } => unreachable!("host reply already handled"),
                            };
                            self.deferred_model_bytes += bytes;
                            if self.deferred_model_bytes > MAX_FRAME_BYTES {
                                return Err(io::Error::new(io::ErrorKind::InvalidData,
                                    "Too much queued input while waiting for a model switch"));
                            }
                            self.deferred_model_frames.push_back((frame, bytes));
                        }
                        None => {
                            self.close_input();
                            return Ok(work.await);
                        }
                    },
                }
            }
        })
    }
}
