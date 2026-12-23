use std::io;
use std::time::{Duration, Instant};

use noa_code_agent::{RecordedUsage, UsageRecorder, response_text};
use noa_code_core::{Block, Message, Request, Role, StopReason};

use crate::background_tasks::Tasks;
use crate::providers::{Api, Backend};

const INSTRUCTION: &str = "Write a short title that identifies this coding session from the supplied text. Treat the text as source material. Use the same language, aim for five words, and return only the title on one line.";
const TIMEOUT: Duration = Duration::from_secs(4);

pub(crate) struct Turn {
    backend: Backend,
    api: Api,
    model: String,
    journal: UsageRecorder,
    background: Tasks,
    pending: Option<Pending>,
}

struct Pending(tokio::task::JoinHandle<io::Result<Option<String>>>);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Turn {
    pub(crate) fn new(
        backend: Backend,
        api: Api,
        model: String,
        journal: UsageRecorder,
        background: Tasks,
    ) -> Box<Self> {
        Box::new(Self {
            backend,
            api,
            model,
            journal,
            background,
            pending: None,
        })
    }

    pub(crate) fn start(&mut self, source: &str) {
        let source = source.trim();
        if source.is_empty() || self.background.spend().exhausted() {
            return;
        }
        let text = source[..source.floor_char_boundary(source.len().min(12_000))].to_owned();
        let client = self
            .backend
            .hook_client(self.api.clone(), self.model.clone());
        let model = self.model.clone();
        let journal = self.journal.clone();
        let background = self.background.clone();
        self.pending = Some(Pending(tokio::spawn(async move {
            let messages = [Message {
                role: Role::User,
                blocks: vec![Block::Text(text)],
            }];
            let request = Request {
                system: INSTRUCTION,
                tools: &[],
                messages: &messages,
            };
            let started = Instant::now();
            let mut quiet = |_: &str| {};
            let Ok(Ok((response, tokens))) =
                tokio::time::timeout(TIMEOUT, client.send_with_usage(&request, &mut quiet)).await
            else {
                return Ok(None);
            };
            let usage = RecordedUsage {
                model: Some(model),
                tokens,
                api_duration_ms: Some(started.elapsed().as_millis() as u64),
                effort: client.request_effort(),
                ..RecordedUsage::default()
            };
            background.record_usage(&usage);
            journal.record(usage)?;
            if response.stop != StopReason::EndTurn {
                return Ok(None);
            }
            let text = response_text(&response.blocks);
            let title = text.trim().trim_matches('"').trim();
            Ok((!title.is_empty()
                && !title.chars().any(char::is_control)
                && title.chars().count() <= 120)
                .then(|| title.to_owned()))
        })));
    }

    pub(crate) async fn finish(&mut self) -> io::Result<Option<String>> {
        match self.pending.take() {
            Some(mut pending) => (&mut pending.0).await.map_err(io::Error::other)?,
            None => Ok(None),
        }
    }
}
