use noa_code_core::{ModelError, sse::SseEvent};

#[derive(Default)]
pub(super) struct BedrockStream {
    pending: Vec<u8>,
}

impl BedrockStream {
    pub(super) fn push(&mut self, bytes: &[u8]) -> Vec<Result<SseEvent, ModelError>> {
        self.pending.extend_from_slice(bytes);
        let mut frames = self.pending.as_slice();
        let mut events = Vec::new();
        loop {
            match Frame::read(frames) {
                Ok(Some((frame, rest))) => {
                    events.push(frame.event());
                    frames = rest;
                }
                Ok(None) => break,
                Err(error) => {
                    events.push(Err(error));
                    frames = &[];
                    break;
                }
            }
        }
        let consumed = self.pending.len() - frames.len();
        self.pending.drain(..consumed);
        events
    }
}

struct Frame<'a> {
    headers: &'a [u8],
    payload: &'a [u8],
}

impl<'a> Frame<'a> {
    fn read(bytes: &'a [u8]) -> Result<Option<(Self, &'a [u8])>, ModelError> {
        let Some(prelude) = bytes.get(..12) else {
            return Ok(None);
        };
        let length = u32_at(prelude, 0) as usize;
        let headers = u32_at(prelude, 4) as usize;
        if length < 16 || headers > length - 16 || crc32(&prelude[..8]) != u32_at(prelude, 8) {
            return Err(invalid_frame());
        }
        let Some(data) = bytes.get(..length) else {
            return Ok(None);
        };
        if crc32(&data[..length - 4]) != u32_at(data, length - 4) {
            return Err(invalid_frame());
        }
        Ok(Some((
            Self {
                headers: &data[12..12 + headers],
                payload: &data[12 + headers..length - 4],
            },
            &bytes[length..],
        )))
    }

    fn event(self) -> Result<SseEvent, ModelError> {
        let mut headers = self.headers;
        let mut message = "";
        let mut kind = "";
        while !headers.is_empty() {
            let width = usize::from(headers[0]);
            let name = headers.get(1..=width).ok_or_else(invalid_frame)?;
            let (tag, remaining) = headers
                .get(width + 1..)
                .and_then(|bytes| bytes.split_first())
                .ok_or_else(invalid_frame)?;
            let (value, remaining) = header_value(*tag, remaining).ok_or_else(invalid_frame)?;
            headers = remaining;
            if *tag == 7 {
                let value = std::str::from_utf8(value).map_err(|_| invalid_frame())?;
                match name {
                    b":message-type" => message = value,
                    b":event-type" | b":exception-type" | b":error-code" => kind = value,
                    _ => {}
                }
            }
        }
        let payload = std::str::from_utf8(self.payload).map_err(|_| invalid_frame())?;
        match (message, kind) {
            ("event", "chunk") => Ok(SseEvent {
                event: String::new(),
                data: payload.to_owned(),
            }),
            ("exception" | "error", _) => {
                let status = match kind {
                    "throttlingException" => 429,
                    "modelTimeoutException" => 408,
                    "modelStreamErrorException" => 424,
                    "internalServerException" => 500,
                    "serviceUnavailableException" => 503,
                    _ => 400,
                };
                if let Some(detail) = super::context_overflow(status, payload) {
                    return Err(ModelError::ContextOverflow(detail));
                }
                Err(ModelError::Http {
                    status,
                    retry_after: None,
                    body: format!("{kind}: {payload}"),
                })
            }
            _ => Err(invalid_frame()),
        }
    }
}

fn header_value(tag: u8, bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (len, bytes) = match tag {
        0 | 1 => (0, bytes),
        2 => (1, bytes),
        3 => (2, bytes),
        4 => (4, bytes),
        5 | 8 => (8, bytes),
        6 | 7 => {
            let (length, bytes) = bytes.split_first_chunk::<2>()?;
            (usize::from(u16::from_be_bytes(*length)), bytes)
        }
        9 => (16, bytes),
        _ => return None,
    };
    bytes.split_at_checked(len)
}

fn invalid_frame() -> ModelError {
    ModelError::Protocol("invalid Amazon Bedrock event stream frame".into())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(bytes[offset..offset + 4].try_into().expect("frame field"))
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let carry = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & carry);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn frame(message: &str, kind: &str, payload: &str) -> Vec<u8> {
        let discriminator = if message == "event" {
            ":event-type"
        } else {
            ":exception-type"
        };
        let mut headers = Vec::new();
        for (name, value) in [(":message-type", message), (discriminator, kind)] {
            headers.push(name.len() as u8);
            headers.extend(name.as_bytes());
            headers.push(7);
            headers.extend((value.len() as u16).to_be_bytes());
            headers.extend(value.as_bytes());
        }
        let mut bytes = Vec::new();
        bytes.extend(((16 + headers.len() + payload.len()) as u32).to_be_bytes());
        bytes.extend((headers.len() as u32).to_be_bytes());
        bytes.extend(crc32(&bytes).to_be_bytes());
        bytes.extend(headers);
        bytes.extend(payload.as_bytes());
        bytes.extend(crc32(&bytes).to_be_bytes());
        bytes
    }

    #[test]
    fn reads_fragmented_bedrock_frames_and_detects_corrupted_checksums() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        let first = frame("event", "chunk", r#"{"type":"message_start"}"#);
        let last = frame("event", "chunk", r#"{"type":"message_stop"}"#);
        let mut stream = BedrockStream::default();
        assert!(stream.push(&first[..7]).is_empty());
        let combined = [&first[7..], &last[..]].concat();
        let events = stream.push(&combined);
        assert_eq!(events.len(), 2);
        assert!(events[0].as_ref().unwrap().data.contains("message_start"));
        assert!(events[1].as_ref().unwrap().data.contains("message_stop"));
        for index in [8, last.len() - 1] {
            let mut corrupt = last.clone();
            corrupt[index] ^= 1;
            assert!(matches!(
                BedrockStream::default().push(&corrupt).as_slice(),
                [Err(ModelError::Protocol(_))]
            ));
        }
    }

    #[test]
    fn bedrock_stream_throttling_retains_http_retry_semantics() {
        let bytes = frame(
            "exception",
            "throttlingException",
            r#"{"message":"Slow down"}"#,
        );
        assert!(matches!(
            BedrockStream::default().push(&bytes).as_slice(),
            [Err(ModelError::Http { status: 429, .. })]
        ));
    }

    #[tokio::test]
    async fn cloud_gateway_response_streams_produce_the_same_text_and_usage() {
        use crate::{AnthropicClient, CloudGateway, CloudGatewayProtocol, CustomHeaders};
        use noa_code_core::{Block, StopReason};

        let events = [
            r#"{"type":"message_start","message":{"usage":{"input_tokens":8}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"fixture"}}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}"#,
            r#"{"type":"message_stop"}"#,
        ];
        let base = "https://cloud-gateway.example.test";
        for protocol in [
            CloudGatewayProtocol::Bedrock,
            CloudGatewayProtocol::Mantle,
            CloudGatewayProtocol::Vertex {
                project: "fixture".into(),
                region: "global".into(),
            },
            CloudGatewayProtocol::Foundry { resource: None },
            CloudGatewayProtocol::ClaudeAws {
                workspace: "wrkspc_fixture".into(),
                region: "us-east-1".into(),
                custom_base: true,
                skip_auth: true,
            },
            CloudGatewayProtocol::ClaudeGoogleCloud {
                project: None,
                workspace: None,
                location: "global".into(),
                custom_base: true,
                skip_auth: true,
            },
        ] {
            let wire: Vec<_> = events
                .into_iter()
                .flat_map(|event| match protocol {
                    CloudGatewayProtocol::Bedrock => frame("event", "chunk", event),
                    CloudGatewayProtocol::Mantle
                    | CloudGatewayProtocol::Vertex { .. }
                    | CloudGatewayProtocol::Foundry { .. }
                    | CloudGatewayProtocol::ClaudeAws { .. }
                    | CloudGatewayProtocol::ClaudeGoogleCloud { .. } => {
                        format!("data: {event}\n\n").into_bytes()
                    }
                })
                .collect();
            let client = AnthropicClient::new(String::new(), base.into())
                .with_cloud_gateway(Some(CloudGateway::new(base, protocol).unwrap()));
            let mut text = String::new();
            let (response, usage) = client
                .read_model_stream(
                    futures_util::stream::iter(wire.chunks(13).map(Ok)),
                    CustomHeaders::default(),
                    None,
                    crate::timeouts::StreamClock::new(
                        crate::TimeoutSettings::default().resolve(crate::Connection::Bedrock, 0),
                        tokio::time::Instant::now(),
                    ),
                    &mut |update| {
                        if let noa_code_core::ModelUpdate::Text(chunk) = update {
                            text.push_str(chunk);
                        }
                    },
                )
                .await
                .unwrap();
            assert_eq!(text, "fixture");
            assert_eq!(response.blocks, [Block::Text("fixture".into())]);
            assert_eq!(response.stop, StopReason::EndTurn);
            assert_eq!(usage.input_tokens, Some(8));
            assert_eq!(usage.output_tokens, Some(4));
        }
    }
}
