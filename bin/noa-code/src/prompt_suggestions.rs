use std::future::Future;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use noa_code_agent::{RecordedUsage, UsageRecorder, response_text};
use noa_code_anthropic::RateLimitTracker;
use noa_code_core::{
    Block, Message, ModelClient, Request, Role, StopReason, ToolSearchCatalog, ToolSpec,
};
use serde_json::{Value, json};

use crate::{background_tasks::Tasks, print_output};

const INSTRUCTION: &str = concat!(
    "Predict the next prompt the user would type after reading the last response. ",
    "Return only one short, natural prompt in the user's language, with no explanation or quotation marks. ",
    "If there is no obvious follow-up, return NO_SUGGESTION. Do not use any tools."
);
const TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) type Work = BoxFuture<'static, io::Result<Option<Value>>>;

#[derive(Default)]
pub(crate) struct Draft {
    pending: Option<Pending>,
    text: Option<String>,
}

struct Pending(tokio::task::JoinHandle<io::Result<Option<String>>>);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Draft {
    pub(crate) fn start(
        &mut self,
        work: impl Future<Output = io::Result<Option<String>>> + Send + 'static,
    ) {
        self.text = None;
        self.pending = Some(Pending(tokio::spawn(work)));
    }

    pub(crate) fn dismiss(&mut self) {
        self.pending = None;
        self.text = None;
    }

    pub(crate) fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn poll(&mut self) -> io::Result<bool> {
        let Some(outcome) = self
            .pending
            .as_mut()
            .and_then(|task| (&mut task.0).now_or_never())
        else {
            return Ok(false);
        };
        self.pending = None;
        self.text = outcome.map_err(io::Error::other)??;
        Ok(self.text.is_some())
    }

    pub(crate) fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    pub(crate) fn input(&mut self, event: &Event, eligible: bool) -> Option<String> {
        let accept = matches!(event, Event::Key(key)
            if key.kind == KeyEventKind::Press
                && key.modifiers == KeyModifiers::NONE
                && matches!(key.code, KeyCode::Tab | KeyCode::Right));
        if matches!(event, Event::Paste(_))
            || matches!(event, Event::Key(key) if key.kind != KeyEventKind::Release)
        {
            self.pending = None;
            let text = self.text.take();
            if accept && eligible {
                return text;
            }
        }
        None
    }
}

pub(crate) async fn initial_example(cwd: &Path) -> io::Result<Option<String>> {
    let mut command = tokio::process::Command::from(crate::worktree::git(cwd));
    let output = command
        .args([
            "log",
            "-1",
            "--format=",
            "--name-only",
            "-z",
            "--relative",
            "--no-renames",
            "--",
            ".",
        ])
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let Ok(Ok(output)) = tokio::time::timeout(TIMEOUT, output).await else {
        return Ok(None);
    };
    if !output.status.success() {
        return Ok(None);
    }
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|name| std::str::from_utf8(name).ok())
        .find(|name| {
            !name.is_empty() && !name.chars().any(char::is_control) && cwd.join(name).is_file()
        })
        .map(|name| {
            format!(
                "Review recent changes to {}",
                noa_code_tools::file_mentions::format_completion(name).trim_end()
            )
        }))
}

pub(crate) fn parse_switch(value: &str) -> Result<bool, &'static str> {
    match value {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err("expected true, false, 1, 0, yes, no, on, or off"),
    }
}

pub(crate) fn within_rate_limits(
    limits: Option<&RateLimitTracker>,
    allow_near_limit: bool,
) -> bool {
    let Some(limits) = limits.map(RateLimitTracker::snapshot) else {
        return true;
    };
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    [limits.five_hour, limits.seven_day, limits.spend_limit]
        .into_iter()
        .flatten()
        .filter(|window| window.resets_at > now)
        .all(|window| window.used_percentage < if allow_near_limit { 100.0 } else { 95.0 })
}

pub(crate) struct Prediction {
    client: Box<dyn ModelClient>,
    model: String,
    system: String,
    tools: Vec<ToolSpec>,
    catalog: Option<(String, Vec<ToolSpec>)>,
    messages: Vec<Message>,
}

impl Prediction {
    pub(crate) fn new(
        client: Box<dyn ModelClient>,
        model: &str,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
        reply: &[Block],
    ) -> Self {
        let mut messages = request.messages.to_vec();
        messages.push(Message {
            role: Role::Assistant,
            blocks: reply.to_vec(),
        });
        messages.push(Message {
            role: Role::User,
            blocks: vec![Block::Text(INSTRUCTION.into())],
        });
        Self {
            client,
            model: model.to_owned(),
            system: request.system.to_owned(),
            tools: request.tools.to_vec(),
            catalog: catalog
                .map(|catalog| (catalog.search_name.to_owned(), catalog.definitions.to_vec())),
            messages,
        }
    }

    pub(crate) async fn run(
        self,
        session_id: String,
        journal: UsageRecorder,
        background: Tasks,
    ) -> io::Result<Option<Value>> {
        let Some(suggestion) = self.suggest(journal, background).await? else {
            return Ok(None);
        };
        let mut event = json!({"type":"prompt_suggestion","suggestion":suggestion});
        print_output::identify_event(&session_id, &mut event)?;
        Ok(Some(event))
    }

    pub(crate) async fn suggest(
        self,
        journal: UsageRecorder,
        background: Tasks,
    ) -> io::Result<Option<String>> {
        if background.spend().exhausted() {
            return Ok(None);
        }
        let request = Request {
            system: &self.system,
            tools: &self.tools,
            messages: &self.messages,
        };
        let started = Instant::now();
        let send = async {
            let mut quiet = |_: &str| {};
            match &self.catalog {
                Some((name, tools)) => {
                    self.client
                        .send_with_tool_search(
                            &request,
                            ToolSearchCatalog {
                                search_name: name,
                                definitions: tools,
                            },
                            &mut quiet,
                        )
                        .await
                }
                None => self.client.send_with_usage(&request, &mut quiet).await,
            }
        };
        let Ok(Ok((response, tokens))) = tokio::time::timeout(TIMEOUT, send).await else {
            return Ok(None);
        };
        let usage = RecordedUsage {
            model: Some(self.model),
            tokens,
            api_duration_ms: Some(started.elapsed().as_millis() as u64),
            effort: self.client.request_effort(),
            ..RecordedUsage::default()
        };
        background.record_usage(&usage);
        journal.record(usage)?;
        if response.stop != StopReason::EndTurn {
            return Ok(None);
        }
        let text = response_text(&response.blocks);
        let suggestion = text.trim();
        if suggestion.is_empty()
            || suggestion == "NO_SUGGESTION"
            || suggestion.chars().any(char::is_control)
            || suggestion.chars().count() > 200
        {
            return Ok(None);
        }
        Ok(Some(suggestion.to_owned()))
    }
}
