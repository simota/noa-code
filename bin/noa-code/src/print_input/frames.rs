use std::io::{self, BufRead, Read};

use noa_code_core::{Block, Image};
use serde_json::{Value, json};

use super::{BoundCommand, ClipboardInput, MAX_FRAME_BYTES, UserInput};
use crate::managed_sessions::parse_session_id;

pub(super) enum Frame {
    User(UserInput),
    Control { id: String, request: Value },
    HostResponse { id: String, response: Value },
}

pub(super) struct FrameReader<R> {
    pub(super) reader: R,
    pub(super) line: usize,
    pub(super) offset: u64,
    pub(super) allow_empty: bool,
}

#[derive(Clone, Copy)]
pub(super) struct FrameLocation {
    pub(super) offset: u64,
    pub(super) length: usize,
}

impl FrameLocation {
    pub(super) fn value(self, text: &str) -> Value {
        json!({"inputOffset":self.offset,"inputLength":self.length,"text":text})
    }
}

pub(crate) fn read_recalled_clipboard(
    input: &std::fs::File,
    reference: &Value,
) -> io::Result<crate::tui::QueuedDraft> {
    let offset = reference["inputOffset"]
        .as_u64()
        .ok_or_else(invalid_clipboard_reference)?;
    let length = reference["inputLength"]
        .as_u64()
        .and_then(|length| usize::try_from(length).ok())
        .ok_or_else(invalid_clipboard_reference)?;
    read_clipboard_at(input, offset, length)
}

fn invalid_clipboard_reference() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid clipboard input reference.",
    )
}

pub(crate) fn read_clipboard_at(
    input: &std::fs::File,
    offset: u64,
    length: usize,
) -> io::Result<crate::tui::QueuedDraft> {
    use std::os::unix::fs::FileExt;

    if !(2..=MAX_FRAME_BYTES + 1).contains(&length) {
        return Err(invalid_clipboard_reference());
    }
    let mut bytes = vec![0; length];
    input.read_exact_at(&mut bytes, offset)?;
    if !bytes.ends_with(b"\n") {
        return Err(invalid_clipboard_reference());
    }
    let mut reader = FrameReader {
        reader: io::Cursor::new(bytes),
        line: 0,
        offset,
        allow_empty: false,
    };
    match reader.read_frame()? {
        Some(Frame::User(input))
            if reader.offset
                == offset
                    .checked_add(length as u64)
                    .ok_or_else(invalid_clipboard_reference)? =>
        {
            input
                .clipboard
                .map(|clipboard| clipboard.draft)
                .ok_or_else(invalid_clipboard_reference)
        }
        _ => Err(invalid_clipboard_reference()),
    }
}

impl<R: BufRead> FrameReader<R> {
    pub(super) fn read_frame(&mut self) -> io::Result<Option<Frame>> {
        let mut line = Vec::new();
        loop {
            line.clear();
            let bytes = self
                .reader
                .by_ref()
                .take((MAX_FRAME_BYTES + 2) as u64)
                .read_until(b'\n', &mut line)?;
            if bytes == 0 {
                return Ok(None);
            }
            let location = FrameLocation {
                offset: self.offset,
                length: bytes,
            };
            self.offset += bytes as u64;
            self.line += 1;
            let line = line.strip_suffix(b"\n").unwrap_or(&line);
            if line.len() > MAX_FRAME_BYTES {
                return Err(self.invalid("frame exceeds 10 MiB"));
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let frame: Value =
                serde_json::from_slice(line).map_err(|_| self.invalid("invalid JSON"))?;
            match frame["type"].as_str() {
                Some("user") => {
                    return self
                        .user_input(frame, line.len(), location)
                        .map(Frame::User)
                        .map(Some);
                }
                Some("control_request") => {
                    let mut frame = frame;
                    let id = frame["request_id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .ok_or_else(|| self.invalid("control request ID is missing"))?
                        .to_owned();
                    if frame["request"]["subtype"]
                        == crate::background_sessions::RUN_COMMAND_BINDING
                        && let Some(command) = frame["request"]["command"].as_str()
                    {
                        return Ok(Some(Frame::User(UserInput {
                            text: command.to_owned(),
                            content: Value::String(command.to_owned()),
                            blocks: Vec::new(),
                            uuid: None,
                            bytes: line.len(),
                            send_now: false,
                            bound_command: Some(BoundCommand::Pending),
                            diff: None,
                            clipboard: None,
                            ide_selection: Default::default(),
                        })));
                    }
                    return Ok(Some(Frame::Control {
                        id,
                        request: frame["request"].take(),
                    }));
                }
                Some("control_response") => {
                    let mut frame = frame;
                    let response = frame["response"].take();
                    let id = response["request_id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .ok_or_else(|| self.invalid("control response ID is missing"))?
                        .to_owned();
                    return Ok(Some(Frame::HostResponse { id, response }));
                }
                Some("keep_alive") => {}
                _ => return Err(self.invalid("unsupported frame type")),
            }
        }
    }

    fn user_input(
        &self,
        mut frame: Value,
        bytes: usize,
        location: FrameLocation,
    ) -> io::Result<UserInput> {
        if !frame["parent_tool_use_id"].is_null() || frame["message"]["role"] != "user" {
            return Err(self.invalid("expected a top-level user message"));
        }
        let uuid = match frame.get_mut("uuid").map(Value::take) {
            None | Some(Value::Null) => None,
            Some(Value::String(uuid)) if parse_session_id(&uuid).is_ok() => Some(uuid),
            _ => return Err(self.invalid("user message UUID is invalid")),
        };
        let send_now = frame["noa_send_now"] == true;
        let diff = frame
            .get("noa_diff")
            .map(|value| {
                crate::review::PromptDiff::from_value(value)
                    .ok_or_else(|| self.invalid("diff attachment is invalid"))
            })
            .transpose()?;
        let content = frame["message"]["content"].take();
        let mut blocks = Vec::new();
        let text = self.content_text(&content, &mut blocks)?;
        let clipboard = frame
            .get("noa_clipboard")
            .map(|layout| {
                let draft = crate::tui::QueuedDraft::read_clipboard_layout(layout, &blocks)
                    .ok_or_else(|| self.invalid("clipboard image positions are invalid"))?;
                Ok::<_, io::Error>(Box::new(ClipboardInput {
                    draft,
                    source: Some(location),
                }))
            })
            .transpose()?;
        let text = if let Some(clipboard) = &clipboard {
            clipboard.draft.text.clone()
        } else if text.trim().is_empty() {
            if !blocks.is_empty() {
                "[Image attachment]".to_owned()
            } else if self.allow_empty {
                String::new()
            } else {
                return Err(self.invalid("user message is empty"));
            }
        } else {
            text
        };
        Ok(UserInput {
            text,
            blocks,
            content,
            uuid,
            bytes,
            send_now,
            bound_command: None,
            diff,
            clipboard,
            ide_selection: Default::default(),
        })
    }

    fn content_text(&self, content: &Value, blocks: &mut Vec<Block>) -> io::Result<String> {
        match content {
            Value::String(text) => Ok(text.clone()),
            Value::Array(content) => {
                let mut text_parts = Vec::new();
                let mut has_image = false;
                for block in content {
                    match block["type"].as_str() {
                        Some("text") => {
                            let text = block["text"]
                                .as_str()
                                .ok_or_else(|| self.invalid("text block is missing its text"))?;
                            text_parts.push(text);
                            blocks.push(Block::Text(text.to_owned()));
                        }
                        Some("image") => {
                            let source = &block["source"];
                            if source["type"] != "base64" {
                                return Err(self.invalid("image source must be inline base64"));
                            }
                            let image = source["media_type"]
                                .as_str()
                                .zip(source["data"].as_str())
                                .and_then(|(media_type, data)| Image::from_base64(media_type, data))
                                .ok_or_else(|| {
                                    self.invalid(
                                        "invalid base64 image or unsupported image MIME type",
                                    )
                                })?;
                            blocks.push(Block::Image(image));
                            has_image = true;
                        }
                        _ => {
                            return Err(
                                self.invalid("user content supports only text and image blocks")
                            );
                        }
                    }
                }
                if !has_image {
                    blocks.clear();
                }
                Ok(text_parts.join("\n\n"))
            }
            _ => Err(self.invalid("user content must be text or an array of content blocks")),
        }
    }

    fn invalid(&self, reason: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("stream-json input on line {}: {reason}", self.line),
        )
    }
}
