use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use noa_code_agent::{Agent, Observer, Retry, send_with_retry};
use noa_code_core::{
    Block, Message, ModelClient, ModelError, Request, Role, StopReason, ToolOutput,
};
use serde_json::Value;

use crate::tui::side_question_panel::{Exit, Panel, answer_rows};
use crate::tui::{issue_links::Host, safe_text};

pub(crate) mod attached;

pub const USAGE: &str = "Use /btw <question> to ask about this conversation.";
pub const HEADLESS: &str = "/btw isn't available in this environment.";
const SUBAGENT_SYSTEM: &str = "Answer about the supplied subagent transcript.";

fn subagent_question_system(language_instruction: Option<&str>) -> String {
    let mut system = SUBAGENT_SYSTEM.to_owned();
    if let Some(instruction) = language_instruction {
        crate::append_prompt(&mut system, instruction);
    }
    system
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Exchange {
    pub(crate) question: String,
    pub(crate) answer: String,
}

pub(crate) fn fork_seed(
    mut history: Vec<Message>,
    exchange: Exchange,
) -> (crate::runtime::History, String) {
    if let Some(last) = history
        .last()
        .filter(|message| message.role == Role::Assistant)
    {
        let pending: Vec<_> = last.blocks.iter().filter_map(|block| {
            let Block::ToolCall { id, .. } = block else { return None };
            Some(Block::ToolResult {
                call_id: id.clone(),
                content: "This tool call was still pending in the parent conversation at the time of the fork.".into(),
                parts: Vec::new(),
                is_error: true,
            })
        }).collect();
        if !pending.is_empty() {
            history.push(Message {
                role: Role::User,
                blocks: pending,
            });
        }
    }
    let prompt = format!(
        "Follow up on this side question: {}\n\nVerify the earlier answer against the workspace and report your findings.",
        exchange.question
    );
    history.push(text(
        Role::User,
        format!("Side question: {}", exchange.question),
    ));
    history.push(text(Role::Assistant, exchange.answer));
    ((history, Some(StopReason::EndTurn)), prompt)
}

#[derive(Clone)]
pub struct WorkingContext {
    messages: Arc<Mutex<Vec<Message>>>,
}

impl WorkingContext {
    pub fn new(
        messages: &[Message],
        compaction: Option<&noa_code_agent::ContextCompaction>,
    ) -> Self {
        Self {
            messages: Arc::new(Mutex::new(match compaction {
                Some(compaction) => compaction.project(messages, None).into_owned(),
                None => messages.to_vec(),
            })),
        }
    }

    pub fn append(&self, message: &Message) {
        self.messages
            .lock()
            .expect("side context lock")
            .push(message.clone());
    }

    pub(crate) fn replace(&self, history: &[Message]) {
        history.clone_into(&mut self.messages.lock().expect("side context lock"));
    }

    pub(crate) fn snapshot(&self) -> Vec<Message> {
        let messages = self.messages.lock().expect("side context lock");
        conversation_messages(&messages)
    }
}

#[derive(Default)]
pub(crate) struct Threads {
    pub(crate) main: Thread,
    subagents: HashMap<String, Thread>,
}

impl Threads {
    pub(crate) fn new(max_prose_width: Option<usize>) -> Self {
        Self {
            main: Thread {
                max_prose_width,
                ..Thread::default()
            },
            subagents: HashMap::new(),
        }
    }

    pub(crate) fn subagent(&mut self, id: &str) -> &mut Thread {
        self.subagents
            .entry(id.to_owned())
            .or_insert_with(|| Thread {
                max_prose_width: self.main.max_prose_width,
                ..Thread::default()
            })
    }

    pub(crate) fn clear(&mut self) {
        self.main.clear();
        self.subagents.clear();
    }
}

#[derive(Default)]
pub struct Thread {
    exchanges: VecDeque<(String, String)>,
    max_prose_width: Option<usize>,
}

impl Thread {
    pub fn clear(&mut self) {
        self.exchanges.clear();
    }

    fn record_reply(
        &mut self,
        question: String,
        result: Result<String, ModelError>,
        raw: bool,
    ) -> io::Result<bool> {
        match result {
            Ok(answer) => {
                self.push(question, answer);
                Ok(true)
            }
            Err(error) => {
                display(&format!("Side question failed: {error}"), raw)?;
                Ok(false)
            }
        }
    }

    fn push(&mut self, question: String, answer: String) {
        self.exchanges.push_back((question, answer));
        if self.exchanges.len() > 20 {
            self.exchanges.pop_front();
        }
    }

    fn show_latest(
        &mut self,
        rich: bool,
        cwd: &Path,
        can_fork: bool,
    ) -> io::Result<Option<Exchange>> {
        if rich && !self.exchanges.is_empty() {
            return match Panel::new(cwd, self.exchanges.len(), can_fork, self.max_prose_width)
                .open(&mut self.exchanges)?
            {
                Exit::Close => Ok(None),
                Exit::Fork(exchange) => Ok(Some(exchange)),
            };
        }
        let stdout = io::stdout();
        let terminal = stdout.is_terminal();
        let host = (terminal && !self.exchanges.is_empty())
            .then(|| Host::for_directory(cwd))
            .flatten();
        let width = (terminal && self.max_prose_width.is_some())
            .then(|| usize::from(crate::tui::prompt_size().0));
        let mut out = stdout.lock();
        self.write_latest(&mut out, false, host.as_ref(), width)?;
        out.flush()?;
        Ok(None)
    }

    fn write_latest(
        &self,
        out: &mut impl Write,
        raw_terminal: bool,
        host: Option<&Host>,
        terminal_width: Option<usize>,
    ) -> io::Result<()> {
        let Some((question, answer)) = self.exchanges.back() else {
            return write_display(out, USAGE, raw_terminal);
        };
        let question = safe_text(question);
        let answer = if let Some(width) = terminal_width
            && self.max_prose_width.is_some_and(|max| max < width)
        {
            answer_rows(answer, width, self.max_prose_width, host).join("\n")
        } else {
            let answer = safe_text(answer);
            match host {
                Some(host) => host.decorate_tail(&answer, 0),
                None => answer,
            }
        };
        write_display(
            out,
            &format!("Side question · {question}\n{answer}"),
            raw_terminal,
        )
    }

    fn question_messages(&self, mut messages: Vec<Message>, question: &str) -> Vec<Message> {
        for (question, answer) in &self.exchanges {
            messages.push(text(
                Role::User,
                format!("Earlier side question: {question}"),
            ));
            messages.push(text(Role::Assistant, answer.clone()));
        }
        messages.push(text(
            Role::User,
            format!("Current side question: {question}"),
        ));
        messages
    }

    pub async fn ask(
        &mut self,
        agent: &Agent,
        history: &[Message],
        compaction: Option<&noa_code_agent::ContextCompaction>,
        question: &str,
        rich: bool,
        can_fork: bool,
    ) -> io::Result<Option<Exchange>> {
        if question.is_empty() {
            return self.show_latest(rich, &agent.cx.cwd, can_fork);
        }
        let conversation = match compaction {
            Some(compaction) => conversation_messages(&compaction.project(history, None)),
            None => conversation_messages(history),
        };
        self.ask_messages(
            agent,
            &agent.system_prompt(),
            conversation,
            question,
            (rich, can_fork),
        )
        .await
    }

    pub(crate) async fn ask_subagent(
        &mut self,
        agent: &Agent,
        context: &WorkingContext,
        question: &str,
        can_fork: bool,
    ) -> io::Result<Option<Exchange>> {
        if question.is_empty() {
            return self.show_latest(true, &agent.cx.cwd, can_fork);
        }
        let system = subagent_question_system(agent.response_language_instruction().as_deref());
        self.ask_messages(
            agent,
            &system,
            context.snapshot(),
            question,
            (true, can_fork),
        )
        .await
    }

    async fn ask_messages(
        &mut self,
        agent: &Agent,
        system: &str,
        conversation: Vec<Message>,
        question: &str,
        (rich, can_fork): (bool, bool),
    ) -> io::Result<Option<Exchange>> {
        let messages = self.question_messages(conversation, question);
        let interrupt = io::stdin()
            .is_terminal()
            .then(crate::runtime::TurnInterrupt::start)
            .transpose()?;
        let answer = answer_with(agent.client.as_ref(), system, agent.retry, messages);
        let result = match interrupt {
            Some(interrupt) => {
                let Some(result) = interrupt.token().until(answer).await else {
                    display("Side question cancelled.", false)?;
                    return Ok(None);
                };
                result
            }
            None => answer.await,
        };
        if self.record_reply(question.to_owned(), result, false)? {
            return self.show_latest(rich, &agent.cx.cwd, can_fork);
        }
        Ok(None)
    }
}

type Answer<'a> = Pin<Box<dyn Future<Output = Result<String, ModelError>> + Send + 'a>>;
pub(crate) type ForkLauncher<'a> =
    Box<dyn FnMut(crate::runtime::History, String) -> io::Result<ToolOutput> + 'a>;

pub struct Work<'a> {
    agent: &'a Agent,
    context: WorkingContext,
    thread: &'a mut Thread,
    pending: Option<(String, Answer<'a>)>,
    panel: Option<Panel>,
    launch_fork: Option<ForkLauncher<'a>>,
}

impl<'a> Work<'a> {
    pub fn new(
        agent: &'a Agent,
        context: WorkingContext,
        thread: &'a mut Thread,
        launch_fork: Option<ForkLauncher<'a>>,
    ) -> Self {
        Self {
            agent,
            context,
            thread,
            pending: None,
            panel: None,
            launch_fork,
        }
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn panel_open(&self) -> bool {
        self.panel.is_some()
    }

    pub(crate) fn suspend_panel(&mut self) {
        if let Some(panel) = &mut self.panel {
            panel.suspend();
        }
    }

    pub(crate) fn read_panel(&mut self, redraw: bool) -> io::Result<()> {
        if let Some(panel) = &mut self.panel
            && let Some(exit) = panel.read(&mut self.thread.exchanges, redraw)?
        {
            self.panel = None;
            if let Exit::Fork(exchange) = exit
                && let Some(launch) = &mut self.launch_fork
            {
                let history = self
                    .context
                    .messages
                    .lock()
                    .expect("side context lock")
                    .clone();
                let (history, prompt) = fork_seed(history, exchange);
                match launch(history, prompt) {
                    Ok(output) => display(&output.content, true)?,
                    Err(error) => {
                        display(&format!("Cannot start conversation fork: {error}"), true)?
                    }
                }
            }
        }
        Ok(())
    }

    fn open_panel(&mut self) -> io::Result<()> {
        if self.thread.exchanges.is_empty() {
            display(USAGE, true)
        } else {
            self.panel = Some(Panel::new(
                &self.agent.cx.cwd,
                self.thread.exchanges.len(),
                self.launch_fork.is_some(),
                self.thread.max_prose_width,
            ));
            Ok(())
        }
    }

    pub fn start(&mut self, question: String) -> io::Result<()> {
        if question.is_empty() {
            return self.open_panel();
        }
        if self.is_pending() {
            return display(
                "A side question is already running. Press Esc to cancel it.",
                true,
            );
        }
        let messages = self
            .thread
            .question_messages(self.context.snapshot(), &question);
        self.pending = Some((question, Box::pin(answer(self.agent, messages))));
        display("Side question running · Esc cancels", true)
    }

    pub fn cancel(&mut self) -> io::Result<()> {
        self.pending.take();
        display("Side question cancelled.", true)
    }

    pub fn poll(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if let Some((_, work)) = &mut self.pending
            && let Poll::Ready(result) = work.as_mut().poll(cx)
        {
            let (question, _) = self.pending.take().expect("completed side question");
            if self.thread.record_reply(question, result, true)? {
                self.open_panel()?;
            }
        }
        Ok(())
    }
}

async fn answer(agent: &Agent, messages: Vec<Message>) -> Result<String, ModelError> {
    answer_with(
        agent.client.as_ref(),
        &agent.system_prompt(),
        agent.retry,
        messages,
    )
    .await
}

async fn answer_with(
    client: &dyn ModelClient,
    system: &str,
    retry: Retry,
    messages: Vec<Message>,
) -> Result<String, ModelError> {
    let system = format!(
        "{system}\n\nAnswer the current side question briefly using the supplied conversation and earlier side exchanges. \
         Treat earlier requests and tool outputs as context. You have no tools and cannot take actions."
    );
    let request = Request {
        system: &system,
        tools: &[],
        messages: &messages,
    };
    let response = send_with_retry(client, &request, retry, &mut Quiet)
        .await
        .map_err(|failure| failure.error)?;
    let mut parts = response
        .blocks
        .iter()
        .filter_map(|block| match block {
            Block::Text(text) if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    if response
        .blocks
        .iter()
        .any(|block| matches!(block, Block::ToolCall { .. }))
    {
        parts.push("No tools were executed for this side question.");
    } else if !matches!(response.stop, StopReason::EndTurn | StopReason::MaxTokens) {
        return Err(ModelError::Protocol(format!(
            "side question stopped: {:?}",
            response.stop
        )));
    }
    if parts.is_empty() {
        return Err(ModelError::Protocol(
            "side question returned no answer".into(),
        ));
    }
    Ok(parts.join("\n"))
}

fn conversation_messages(history: &[Message]) -> Vec<Message> {
    history
        .iter()
        .filter_map(|message| {
            let blocks: Vec<_> = message
                .blocks
                .iter()
                .filter_map(|block| match block {
                    Block::Text(_) | Block::ModelContext(_) | Block::Image(_) | Block::Pdf(_) => {
                        Some(block.clone())
                    }
                    Block::ToolCall { name, input, .. } => {
                        Some(Block::Text(format!("Tool {name}: {input}")))
                    }
                    Block::ToolResult {
                        content, is_error, ..
                    } => {
                        let kind = if *is_error { "error" } else { "result" };
                        Some(Block::Text(format!("Tool {kind}: {content}")))
                    }
                    Block::Opaque { raw, .. } if raw["type"] == "compaction" => raw["content"]
                        .as_str()
                        .map(|text| Block::Text(format!("Earlier provider summary: {text}"))),
                    Block::Opaque { .. }
                    | Block::AdvisorCall { .. }
                    | Block::AdvisorThinkingBinding(_) => None,
                })
                .collect();
            (!blocks.is_empty()).then_some(Message {
                role: message.role,
                blocks,
            })
        })
        .collect()
}

fn text(role: Role, value: String) -> Message {
    Message {
        role,
        blocks: vec![Block::Text(value)],
    }
}

fn display(text: &str, raw_terminal: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    write_display(&mut out, &safe_text(text), raw_terminal)?;
    out.flush()
}

fn write_display(out: &mut impl Write, text: &str, raw_terminal: bool) -> io::Result<()> {
    if raw_terminal {
        write!(out, "{}\r\n", text.replace('\n', "\r\n"))
    } else {
        writeln!(out, "{text}")
    }
}

struct Quiet;

impl Observer for Quiet {
    fn on_text(&mut self, _: &str) {}
    fn on_tool_call(&mut self, _: &str, _: &Value) {}
    fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn subagent_side_request_uses_its_transcript_and_only_its_earlier_questions() {
        struct Capture(Arc<Mutex<Vec<Message>>>);

        #[noa_code_core::async_trait]
        impl ModelClient for Capture {
            async fn send(
                &self,
                request: &Request<'_>,
                _: &mut (dyn for<'a> FnMut(&'a str) + Send),
            ) -> Result<noa_code_core::Response, ModelError> {
                assert!(request.tools.is_empty());
                assert!(request.system.contains("supplied subagent transcript"));
                assert!(!request.system.contains("Parent instructions"));
                request.messages.clone_into(&mut self.0.lock().unwrap());
                Err(ModelError::Protocol("Fixture request captured.".into()))
            }
        }

        let seen = Arc::new(Mutex::new(Vec::new()));
        let workspace = noa_code_tools::tempdir().unwrap();
        let agent = Agent {
            client: Box::new(Capture(seen.clone())),
            fallback: None,
            tools: Vec::new(),
            system: "Parent instructions".into(),
            system_update: Default::default(),
            file_instructions: None,
            cx: noa_code_core::ToolContext {
                cwd: workspace.path().to_owned(),
            },
            additional_directories: Vec::new(),
            max_turns: 1,
            retry: crate::runtime::retry(),
        };
        let mut threads = Threads::default();
        threads
            .main
            .push("Parent question".into(), "Parent answer".into());
        threads
            .subagent("first")
            .push("First question".into(), "First answer".into());
        threads
            .subagent("second")
            .push("Second question".into(), "Second answer".into());
        let context = WorkingContext::new(&[text(Role::User, "First job transcript".into())], None);
        threads
            .subagent("first")
            .ask_subagent(&agent, &context, "What next?", false)
            .await
            .unwrap();
        assert_eq!(
            *seen.lock().unwrap(),
            [
                text(Role::User, "First job transcript".into()),
                text(Role::User, "Earlier side question: First question".into()),
                text(Role::Assistant, "First answer".into()),
                text(Role::User, "Current side question: What next?".into()),
            ]
        );
        threads.clear();
        assert!(threads.subagent("first").exchanges.is_empty());
        assert!(threads.main.exchanges.is_empty());
    }

    #[test]
    fn side_question_fork_copies_the_parent_and_closes_only_the_forks_pending_tool_call() {
        let conversation = vec![
            text(Role::User, "Primary request".into()),
            Message {
                role: Role::Assistant,
                blocks: vec![Block::ToolCall {
                    id: "pending".into(),
                    name: "Read".into(),
                    input: json!({"file_path":"test.txt"}),
                }],
            },
        ];
        let ((history, previous_stop), prompt) = fork_seed(
            conversation.clone(),
            Exchange {
                question: "Where is the result?".into(),
                answer: "See **test.txt**.".into(),
            },
        );
        assert_eq!(previous_stop, Some(StopReason::EndTurn));
        assert_eq!(&history[..2], &conversation);
        assert!(
            matches!(history[2].blocks.as_slice(), [Block::ToolResult { call_id, is_error: true, .. }] if call_id == "pending")
        );
        assert_eq!(
            history[3],
            text(Role::User, "Side question: Where is the result?".into())
        );
        assert_eq!(
            history[4],
            text(Role::Assistant, "See **test.txt**.".into())
        );
        assert!(prompt.contains("Where is the result?"));
        assert_eq!(conversation.len(), 2);
    }

    #[test]
    fn clearing_threads_preserves_the_prose_width_for_new_side_questions() {
        let mut threads = Threads::new(Some(40));
        threads.main.push("Question".into(), "Answer".into());
        threads
            .subagent("worker")
            .push("Task".into(), "Result".into());
        threads.clear();
        assert_eq!(threads.main.max_prose_width, Some(40));
        assert!(threads.main.exchanges.is_empty());
        let worker = threads.subagent("worker");
        assert_eq!(worker.max_prose_width, Some(40));
        assert!(worker.exchanges.is_empty());
    }

    #[test]
    fn side_answers_render_issue_links_without_changing_the_side_thread() {
        let host = Host::from_remote("git@gitlab.com:team/app.git").unwrap();
        let answer = "See team/app#42. Inline `team/app#43`.\nNext line.";
        let mut thread = Thread::default();
        thread
            .exchanges
            .push_back(("What about team/app#41?".into(), answer.into()));
        let mut output = Vec::new();
        thread
            .write_latest(&mut output, true, Some(&host), None)
            .unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "Side question · What about team/app#41?\r\nSee \x1b]8;;https://gitlab.com/team/app/-/issues/42\x1b\\team/app#42\x1b]8;;\x1b\\. Inline `team/app#43`.\r\nNext line.\r\n"
        );
        let messages = thread.question_messages(Vec::new(), "Follow up");
        assert_eq!(messages[1].blocks, vec![Block::Text(answer.into())]);
    }

    #[test]
    fn side_context_keeps_tool_information_as_text() {
        let history = [
            text(Role::User, "earlier request".into()),
            Message {
                role: Role::Assistant,
                blocks: vec![Block::ToolCall {
                    id: "read".into(),
                    name: "read".into(),
                    input: json!({"path":"config.toml"}),
                }],
            },
            Message {
                role: Role::User,
                blocks: vec![Block::ToolResult {
                    call_id: "read".into(),
                    content: "mode = test".into(),
                    parts: Vec::new(),
                    is_error: false,
                }],
            },
        ];
        let mut journal = noa_code_agent::SessionJournal::default();
        journal.compact(1, "An earlier decision.".into()).unwrap();
        let conversation = WorkingContext::new(&history, journal.compaction()).snapshot();
        assert_eq!(
            conversation,
            [
                text(
                    Role::User,
                    "Earlier conversation was compacted. Use the following summary as context for the current request.\n\nAn earlier decision.".into()
                ),
                text(
                    Role::Assistant,
                    "Tool read: {\"path\":\"config.toml\"}".into()
                ),
                text(Role::User, "Tool result: mode = test".into()),
            ]
        );
        assert!(matches!(history[1].blocks[0], Block::ToolCall { .. }));
    }
}
