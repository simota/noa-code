use crate::ModelError;

#[derive(Debug, PartialEq, Eq)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
}

#[derive(Default)]
pub struct SseDecoder {
    line: Vec<u8>,
    event: String,
    data: String,
    after_cr: bool,
    started: bool,
    event_id: Option<String>,
    last_event_id: Option<String>,
    retry_millis: Option<u64>,
}

impl SseDecoder {
    pub fn pending_bytes(&self) -> usize {
        self.line.len()
            + self.event.len()
            + self.data.len()
            + self.event_id.as_ref().map_or(0, String::len)
            + self.last_event_id.as_ref().map_or(0, String::len)
    }

    pub fn last_event_id(&self) -> Option<&str> {
        self.last_event_id.as_deref()
    }

    pub fn retry_millis(&self) -> Option<u64> {
        self.retry_millis
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<Result<SseEvent, ModelError>> {
        self.decode(chunk, None).expect("no SSE event limit")
    }

    pub fn push_bounded(
        &mut self,
        chunk: &[u8],
        limit: usize,
    ) -> Option<Vec<Result<SseEvent, ModelError>>> {
        self.decode(chunk, Some(limit))
    }

    fn decode(
        &mut self,
        mut chunk: &[u8],
        limit: Option<usize>,
    ) -> Option<Vec<Result<SseEvent, ModelError>>> {
        let mut events = Vec::new();
        while !chunk.is_empty() {
            if std::mem::take(&mut self.after_cr) {
                chunk = chunk.strip_prefix(b"\n").unwrap_or(chunk);
            }
            let separator = chunk.iter().position(|b| matches!(b, b'\r' | b'\n'));
            let end = separator.unwrap_or(chunk.len());
            if limit
                .is_some_and(|limit| self.line.len() + end > limit.saturating_add(b"data: ".len()))
            {
                return None;
            }
            self.line.extend_from_slice(&chunk[..end]);
            if separator.is_none() {
                break;
            }
            self.after_cr = chunk[end] == b'\r';
            chunk = &chunk[end + 1..];
            if let Some(event) = self.finish_line().transpose() {
                events.push(event);
            }
            if limit.is_some_and(|limit| self.data.len().saturating_sub(1) > limit) {
                return None;
            }
            self.line.clear();
        }
        Some(events)
    }

    fn finish_line(&mut self) -> Result<Option<SseEvent>, ModelError> {
        let line = std::str::from_utf8(&self.line)
            .map_err(|_| ModelError::Protocol("invalid UTF-8 in SSE stream".into()))?;
        let line = if std::mem::replace(&mut self.started, true) {
            line
        } else {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        };
        if line.is_empty() {
            if let Some(id) = self.event_id.take() {
                self.last_event_id = Some(id);
            }
            let event = std::mem::take(&mut self.event);
            if self.data.pop().is_none() {
                return Ok(None);
            }
            return Ok(Some(SseEvent {
                event: if event.is_empty() {
                    "message".into()
                } else {
                    event
                },
                data: std::mem::take(&mut self.data),
            }));
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => value.clone_into(&mut self.event),
            "id" if !value.contains('\0') => self.event_id = Some(value.into()),
            "retry" if value.bytes().all(|byte| byte.is_ascii_digit()) => {
                if let Ok(value) = value.parse() {
                    self.retry_millis = Some(value);
                }
            }
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_sse_measures_each_event_across_chunks() {
        let mut decoder = SseDecoder::default();
        let events = decoder
            .push_bounded(b"data: 12345678\ndata: \n\ndata: x\n\n", 9)
            .unwrap();
        let data: Vec<_> = events
            .into_iter()
            .map(|event| event.unwrap().data)
            .collect();
        assert_eq!(data, ["12345678\n", "x"]);
        assert!(decoder.push_bounded(b"data: 12345678\r\n", 9).is_some());
        assert!(decoder.push_bounded(b"data: 9\r\n", 9).is_none());
        assert!(
            SseDecoder::default()
                .push_bounded(b"data: 1234567890", 9)
                .is_none()
        );
    }

    #[test]
    fn resume_cursor_is_committed_at_the_event_boundary() {
        let mut decoder = SseDecoder::default();
        assert!(decode(&mut decoder, b"id: first\nretry: 200\ndata:\n").is_empty());
        assert_eq!(decoder.last_event_id(), None);
        assert_eq!(decoder.retry_millis(), Some(200));
        assert_eq!(decode(&mut decoder, b"\nid: incomplete\n").len(), 1);
        assert_eq!(decoder.last_event_id(), Some("first"));
        decode(&mut decoder, b"id:\n\nretry: -3\n\n");
        assert_eq!(decoder.last_event_id(), Some(""));
        assert_eq!(decoder.retry_millis(), Some(200));
    }

    fn decode(decoder: &mut SseDecoder, bytes: &[u8]) -> Vec<SseEvent> {
        decoder
            .push(bytes)
            .into_iter()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn events_split_across_chunks_are_reassembled() {
        let mut decoder = SseDecoder::default();
        assert!(decoder.push(b"event: ping\nda").is_empty());
        let events = decode(&mut decoder, b"ta: {\"a\":1}\n\nevent: x\ndata: 2\n\n");
        assert_eq!(
            events,
            vec![
                SseEvent {
                    event: "ping".into(),
                    data: "{\"a\":1}".into()
                },
                SseEvent {
                    event: "x".into(),
                    data: "2".into()
                },
            ]
        );
    }

    #[test]
    fn multibyte_text_split_mid_character_survives() {
        let mut decoder = SseDecoder::default();
        let payload = "data: 日本\n\n".as_bytes();
        assert!(decoder.push(&payload[..8]).is_empty());
        let events = decode(&mut decoder, &payload[8..]);
        assert_eq!(events[0].data, "日本");
    }

    #[test]
    fn events_do_not_depend_on_where_chunks_split() {
        let stream = "event: a\ndata: 1\n\n: c\r\n\r\nevent: b\r\ndata: x\r\ndata: y\r\n\r\n\
            data: 日\n\n\n\ndata: q\n\r\n\r\ndata: z\r\n\r\ndata: m\n\r\ndata: n\n\ndata: tail"
            .as_bytes();
        let event = |event: &str, data: &str| SseEvent {
            event: event.into(),
            data: data.into(),
        };
        let expected = vec![
            event("a", "1"),
            event("b", "x\ny"),
            event("message", "日"),
            event("message", "q"),
            event("message", "z"),
            event("message", "m"),
            event("message", "n"),
        ];
        for size in 1..=stream.len() {
            let mut decoder = SseDecoder::default();
            let events: Vec<_> = stream
                .chunks(size)
                .flat_map(|chunk| decode(&mut decoder, chunk))
                .collect();
            assert_eq!(events, expected, "chunk size {size}");
            assert_eq!(
                decode(&mut decoder, b"\n\n"),
                vec![event("message", "tail")]
            );
        }
    }

    #[test]
    fn all_sse_line_endings_and_a_leading_bom_work_across_network_reads() {
        let bytes = "\u{feff}data: 前\rdata: 後\r\revent:\r\ndata:\n\r".as_bytes();
        for size in 1..=bytes.len() {
            let mut decoder = SseDecoder::default();
            let events: Vec<_> = bytes
                .chunks(size)
                .flat_map(|chunk| decode(&mut decoder, chunk))
                .collect();
            assert_eq!(
                events,
                [
                    SseEvent {
                        event: "message".into(),
                        data: "前\n後".into()
                    },
                    SseEvent {
                        event: "message".into(),
                        data: String::new()
                    },
                ],
                "chunk size {size}"
            );
        }
    }

    #[test]
    fn crlf_separators_and_comments_are_handled() {
        let mut decoder = SseDecoder::default();
        let events = decode(
            &mut decoder,
            b": keepalive\r\n\r\nevent: a\r\ndata: 1\r\ndata: 2\r\n\r\n",
        );
        assert_eq!(
            events,
            vec![SseEvent {
                event: "a".into(),
                data: "1\n2".into()
            }]
        );
    }
}
