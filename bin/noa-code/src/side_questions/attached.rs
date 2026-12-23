use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use noa_code_agent::{RequestModels, Retry, Session as StoredSession};
use noa_code_core::ModelClient;
use noa_code_tools::TempDir;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};

use super::{Thread, WorkingContext, answer_with, subagent_question_system};
use crate::agent_profiles::Followups;
use crate::background_tasks::{SubagentTask, TaskTranscript, Tasks};
use crate::tui::transcript::Live;

pub(crate) const SOCKET_RECORD: &str = "side-question-socket";

pub(crate) enum Action {
    Ask(String),
    Reopen,
    Dismiss,
    Clear,
    Tasks,
    Summary,
    Inspect(String),
    Back,
}

impl Action {
    fn wire(&self, subagent: Option<&str>) -> Value {
        let mut value = match self {
            Self::Ask(question) => json!({"action":"ask","question":question}),
            Self::Reopen => json!({"action":"reopen"}),
            Self::Dismiss => json!({"action":"dismiss"}),
            Self::Clear => json!({"action":"clear"}),
            Self::Tasks => json!({"action":"tasks"}),
            Self::Summary => json!({"action":"summary"}),
            Self::Inspect(id) => json!({"action":"inspect","id":id}),
            Self::Back => json!({"action":"back"}),
        };
        if let Some(id) = subagent {
            value["subagent"] = json!(id);
        }
        value
    }

    fn read(frame: &str) -> io::Result<(Self, Option<String>)> {
        let value: Value = serde_json::from_str(frame)?;
        let action = match value["action"].as_str() {
            Some("ask") => value["question"]
                .as_str()
                .map(|question| Self::Ask(question.to_owned())),
            Some("reopen") => Some(Self::Reopen),
            Some("dismiss") => Some(Self::Dismiss),
            Some("clear") => Some(Self::Clear),
            Some("tasks") => Some(Self::Tasks),
            Some("summary") => Some(Self::Summary),
            Some("inspect") => value["id"].as_str().map(|id| Self::Inspect(id.to_owned())),
            Some("back") => Some(Self::Back),
            _ => None,
        }
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "Invalid side question action.")
        })?;
        let subagent = serde_json::from_value(value["subagent"].clone())?;
        Ok((action, subagent))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TaskRow {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) status: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TaskView {
    List(Vec<TaskRow>),
    Summary(String),
    Transcript {
        id: String,
        label: String,
        text: String,
    },
}

impl TaskView {
    fn wire(&self) -> Value {
        match self {
            Self::List(rows) => {
                json!({"rows": rows.iter().map(|row| (&row.id, &row.label, &row.status)).collect::<Vec<_>>()})
            }
            Self::Transcript { id, label, text } => json!({"transcript": [id, label, text]}),
            Self::Summary(text) => json!({"summary":text}),
        }
    }

    fn read(mut value: Value) -> io::Result<Self> {
        let data = value.as_object_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "Invalid attached tasks view.")
        })?;
        if let Some(rows) = data.remove("rows") {
            let rows: Vec<(String, String, String)> = serde_json::from_value(rows)?;
            return Ok(Self::List(
                rows.into_iter()
                    .map(|(id, label, status)| TaskRow { id, label, status })
                    .collect(),
            ));
        }
        if let Some(summary) = data.remove("summary") {
            return Ok(Self::Summary(serde_json::from_value(summary)?));
        }
        let (id, label, text) =
            serde_json::from_value(data.remove("transcript").unwrap_or_default())?;
        Ok(Self::Transcript { id, label, text })
    }
}

#[derive(Clone, Default)]
pub(crate) struct Snapshot {
    pub(crate) open: bool,
    pub(crate) exchanges: VecDeque<(String, String)>,
    pub(crate) pending: Option<String>,
    pub(crate) error: Option<(String, String)>,
    pub(crate) tasks: Option<TaskView>,
    pub(crate) notice: Option<String>,
}

impl Snapshot {
    fn wire(&self) -> Value {
        json!({
            "open": self.open,
            "exchanges": self.exchanges,
            "pending": self.pending,
            "error": self.error,
            "tasks": self.tasks.as_ref().map(TaskView::wire),
            "notice": self.notice,
        })
    }

    fn read(frame: &str) -> io::Result<Self> {
        let mut value: serde_json::Map<String, Value> = serde_json::from_str(frame)?;
        Ok(Self {
            open: serde_json::from_value(value.remove("open").unwrap_or_default())?,
            exchanges: serde_json::from_value(value.remove("exchanges").unwrap_or_default())?,
            pending: serde_json::from_value(value.remove("pending").unwrap_or_default())?,
            error: serde_json::from_value(value.remove("error").unwrap_or_default())?,
            tasks: value
                .remove("tasks")
                .filter(|tasks| !tasks.is_null())
                .map(TaskView::read)
                .transpose()?,
            notice: serde_json::from_value(value.remove("notice").unwrap_or_default())?,
        })
    }
}

pub(crate) type ActiveModels = Arc<RwLock<Option<Arc<RequestModels>>>>;

pub(crate) struct Context {
    pub(crate) messages: WorkingContext,
    pub(crate) system: String,
    pub(crate) response_language_instruction: Option<String>,
    pub(crate) retry: Retry,
    pub(crate) client: Arc<dyn ModelClient>,
    pub(crate) active_models: Option<ActiveModels>,
}

#[derive(Default)]
struct SideState {
    thread: Thread,
    open: bool,
    pending: Option<(String, JoinHandle<()>)>,
    error: Option<(String, String)>,
}

impl Drop for SideState {
    fn drop(&mut self) {
        if let Some((_, task)) = &self.pending {
            task.abort();
        }
    }
}

#[derive(Default)]
enum Selection {
    #[default]
    Chat,
    List(Vec<TaskRow>),
    Summary(String),
    Transcript {
        id: String,
        label: String,
        transcript: Live,
    },
}

impl Selection {
    fn scope(&self) -> Option<String> {
        match self {
            Self::Transcript { id, .. } => Some(id.clone()),
            _ => None,
        }
    }

    fn snapshot(&self) -> Option<TaskView> {
        match self {
            Self::Chat => None,
            Self::List(rows) => Some(TaskView::List(rows.clone())),
            Self::Summary(text) => Some(TaskView::Summary(text.clone())),
            Self::Transcript {
                id,
                label,
                transcript,
            } => Some(TaskView::Transcript {
                id: id.clone(),
                label: label.clone(),
                text: transcript.attached_text(),
            }),
        }
    }

    fn changes(&self) -> Option<watch::Receiver<()>> {
        match self {
            Self::Transcript { transcript, .. } => Some(transcript.subagent_changes()),
            _ => None,
        }
    }
}

#[derive(Default)]
struct State {
    context: Option<Context>,
    selection: Selection,
    threads: HashMap<Option<String>, SideState>,
    notice: Option<String>,
}

impl State {
    fn snapshot(&self) -> Snapshot {
        let mut snapshot = Snapshot {
            tasks: self.selection.snapshot(),
            notice: self.notice.clone(),
            ..Snapshot::default()
        };
        if let Some(side) = self
            .threads
            .get(&self.selection.scope())
            .filter(|side| side.open)
        {
            snapshot.open = true;
            snapshot.exchanges = side.thread.exchanges.clone();
            snapshot.pending = side.pending.as_ref().map(|(question, _)| question.clone());
            snapshot.error = side.error.clone();
        }
        snapshot
    }

    fn navigate(&mut self, selection: Selection) {
        if let Some(side) = self.threads.get_mut(&self.selection.scope()) {
            side.open = false;
        }
        self.selection = selection;
    }
}

#[derive(Default)]
struct Session {
    state: Mutex<State>,
    changed: watch::Sender<()>,
    tasks: Tasks,
    saved: Followups,
}

impl Session {
    fn task_catalog(&self) -> io::Result<Vec<SubagentTask>> {
        let mut tasks = self.tasks.subagent_tasks();
        let saved = self.saved.saved_subagent_tasks()?;
        let current: std::collections::HashSet<_> =
            tasks.iter().map(|task| task.id.clone()).collect();
        tasks.extend(saved.into_iter().filter(|task| !current.contains(&task.id)));
        Ok(tasks)
    }

    fn list(&self) -> io::Result<Selection> {
        Ok(Selection::List(
            self.task_catalog()?
                .into_iter()
                .map(|task| TaskRow {
                    id: task.id,
                    label: task.label,
                    status: task.status.to_owned(),
                })
                .collect(),
        ))
    }

    fn inspect(&self, id: &str) -> io::Result<Selection> {
        let task = self
            .task_catalog()?
            .into_iter()
            .find(|task| task.id == id)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "This subagent is unavailable.")
            })?;
        let transcript = match task.transcript {
            TaskTranscript::Live(transcript) => transcript,
            TaskTranscript::Saved(path) => Live::from_saved(&StoredSession::read(&path)?),
        };
        Ok(Selection::Transcript {
            id: task.id,
            label: task.label,
            transcript,
        })
    }

    fn apply(self: &Arc<Self>, action: Action, subagent: Option<String>) {
        let mut state = self.state.lock().expect("attached side questions");
        state.notice = None;
        let scope = state.selection.scope();
        if matches!(
            action,
            Action::Ask(_) | Action::Reopen | Action::Dismiss | Action::Clear
        ) && (scope != subagent
            || matches!(state.selection, Selection::List(_) | Selection::Summary(_)))
        {
            state.notice = Some("The selected transcript changed.".to_owned());
            self.changed.send_replace(());
            return;
        }
        match action {
            Action::Ask(question) if !question.trim().is_empty() => {
                self.ask(&mut state, scope, question);
            }
            Action::Ask(_) | Action::Reopen => {
                let open = state.threads.get_mut(&scope).is_some_and(|side| {
                    side.open = side.pending.is_some()
                        || !side.thread.exchanges.is_empty()
                        || side.error.is_some();
                    side.open
                });
                if !open {
                    state.notice = Some(super::USAGE.to_owned());
                }
            }
            Action::Dismiss => {
                if let Some(side) = state.threads.get_mut(&scope) {
                    side.open = false;
                }
            }
            Action::Clear => {
                if let Some(side) = state.threads.get_mut(&scope) {
                    side.thread.clear();
                    side.error = None;
                }
            }
            Action::Tasks | Action::Summary | Action::Inspect(_) | Action::Back => {
                let selection = match action {
                    Action::Inspect(id) => self.inspect(&id),
                    Action::Tasks => self.list(),
                    Action::Summary => Ok(Selection::Summary(
                        self.tasks.command(crate::background_tasks::Command::List),
                    )),
                    Action::Back
                        if matches!(
                            state.selection,
                            Selection::Transcript { .. } | Selection::Summary(_)
                        ) =>
                    {
                        self.list()
                    }
                    _ => Ok(Selection::Chat),
                };
                match selection {
                    Ok(selection) => state.navigate(selection),
                    Err(error) => {
                        state.notice = Some(format!("Cannot open subagent tasks: {error}"))
                    }
                }
            }
        }
        self.changed.send_replace(());
    }

    fn ask(self: &Arc<Self>, state: &mut State, scope: Option<String>, question: String) {
        let side = state.threads.entry(scope.clone()).or_default();
        side.open = true;
        if side.pending.is_some() {
            return;
        }
        side.error = None;
        let Some(context) = &state.context else {
            side.error = Some((question, "The conversation is still starting.".to_owned()));
            return;
        };
        let active = context
            .active_models
            .as_ref()
            .and_then(|source| source.read().expect("active request models").clone());
        let client = context.client.clone();
        let (system, history) = match &state.selection {
            Selection::Transcript { transcript, .. } => (
                subagent_question_system(context.response_language_instruction.as_deref()),
                transcript.side_context().snapshot(),
            ),
            _ => (context.system.clone(), context.messages.snapshot()),
        };
        let retry = context.retry;
        let messages = side.thread.question_messages(history, &question);
        let session = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            let client = active
                .as_ref()
                .map_or(client.as_ref(), |models| models.client.as_ref());
            let reply = answer_with(client, &system, retry, messages).await;
            if let Some(session) = session.upgrade() {
                let mut state = session.state.lock().expect("attached side questions");
                if let Some(side) = state.threads.get_mut(&scope)
                    && side
                        .pending
                        .as_ref()
                        .is_some_and(|(_, task)| task.id() == tokio::task::id())
                {
                    let (question, _) = side.pending.take().expect("pending side question");
                    match reply {
                        Ok(answer) => side.thread.push(question, answer),
                        Err(error) => {
                            side.error = Some((question, format!("Side question failed: {error}")))
                        }
                    }
                    session.changed.send_replace(());
                }
            }
        });
        side.pending = Some((question, task));
    }

    async fn serve(self: Arc<Self>, stream: impl AsyncRead + AsyncWrite + Unpin) -> io::Result<()> {
        let (read, mut write) = tokio::io::split(stream);
        let mut lines = BufReader::new(read).lines();
        let mut changed = self.changed.subscribe();
        loop {
            let (snapshot, mut transcript_updates) = {
                let state = self.state.lock().expect("attached side questions");
                let updates = state.selection.changes();
                (state.snapshot(), updates)
            };
            write_frame(&mut write, &snapshot.wire()).await?;
            tokio::select! {
                line = lines.next_line() => {
                    let Some(line) = line? else { return Ok(()) };
                    let (action, subagent) = Action::read(&line)?;
                    self.apply(action, subagent);
                }
                _ = changed.changed() => {}
                _ = next_transcript_update(&mut transcript_updates) => {}
            }
            changed.borrow_and_update();
        }
    }
}

async fn next_transcript_update(updates: &mut Option<watch::Receiver<()>>) {
    match updates {
        Some(updates) => {
            let _ = updates.changed().await;
        }
        None => std::future::pending().await,
    }
}

pub(crate) struct Worker {
    session: Arc<Session>,
    record: PathBuf,
    task: JoinHandle<()>,
    _directory: TempDir,
}

impl Worker {
    pub(crate) fn start(input: &Path, tasks: &Tasks, saved: &Followups) -> io::Result<Self> {
        let directory = noa_code_tools::tempdir()?;
        let socket = directory.path().join("btw.sock");
        let listener = UnixListener::bind(&socket)?;
        let record = input.with_file_name(SOCKET_RECORD);
        fs::write(&record, socket.as_os_str().as_encoded_bytes())?;
        let session = Arc::new(Session {
            tasks: tasks.clone(),
            saved: saved.clone(),
            ..Session::default()
        });
        let server = session.clone();
        let task = tokio::spawn(async move {
            let mut clients = JoinSet::new();
            loop {
                tokio::select! {
                    connection = listener.accept() => {
                        let Ok((stream, _)) = connection else { break };
                        clients.spawn(server.clone().serve(stream));
                    }
                    _ = clients.join_next(), if !clients.is_empty() => {}
                }
            }
        });
        Ok(Self {
            session,
            record,
            task,
            _directory: directory,
        })
    }

    pub(crate) fn configure(&self, context: Context) {
        self.session
            .state
            .lock()
            .expect("attached side questions")
            .context = Some(context);
    }

    pub(crate) fn reset(&self) {
        *self.session.state.lock().expect("attached side questions") = State::default();
        self.session.changed.send_replace(());
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.task.abort();
        self.reset();
        let _ = fs::remove_file(&self.record);
    }
}

pub(crate) struct Client {
    commands: mpsc::UnboundedSender<(Action, Option<String>)>,
    pub(crate) snapshots: watch::Receiver<Option<Result<Snapshot, String>>>,
}

impl Client {
    pub(crate) fn connect(socket: PathBuf) -> Self {
        let (commands, actions) = mpsc::unbounded_channel();
        let (outgoing, snapshots) = watch::channel(None);
        tokio::spawn(async move {
            let result = async {
                let stream = UnixStream::connect(socket).await?;
                receive(stream, actions, &outgoing).await
            }
            .await;
            if let Err(error) = result {
                outgoing.send_replace(Some(Err(format!("Side questions unavailable: {error}"))));
            }
        });
        Self {
            commands,
            snapshots,
        }
    }

    pub(crate) fn send(&self, action: Action, subagent: Option<&str>) -> io::Result<()> {
        self.commands
            .send((action, subagent.map(str::to_owned)))
            .map_err(|_| io::Error::other("The side question connection closed."))
    }
}

async fn receive(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    mut actions: mpsc::UnboundedReceiver<(Action, Option<String>)>,
    snapshots: &watch::Sender<Option<Result<Snapshot, String>>>,
) -> io::Result<()> {
    let (read, mut write) = tokio::io::split(stream);
    let mut lines = BufReader::new(read).lines();
    let mut sending = true;
    loop {
        tokio::select! {
            action = actions.recv(), if sending => {
                if let Some((action, subagent)) = action {
                    write_frame(&mut write, &action.wire(subagent.as_deref())).await?;
                } else {
                    write.shutdown().await?;
                    sending = false;
                }
            }
            line = lines.next_line() => {
                match line? {
                    Some(line) => { snapshots.send_replace(Some(Ok(Snapshot::read(&line)?))); }
                    None if sending => return Err(io::Error::other("The background worker disconnected.")),
                    None => return Ok(()),
                }
            }
        }
    }
}

async fn write_frame(writer: &mut (impl AsyncWrite + Unpin), value: &Value) -> io::Result<()> {
    let mut frame = serde_json::to_vec(value)?;
    frame.push(b'\n');
    writer.write_all(&frame).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_code_core::{Block, Message, ModelError, Request, Response, Role, StopReason};
    use tokio::sync::{Notify, oneshot};

    type SeenRequest = oneshot::Sender<(String, Vec<Message>)>;

    struct FixtureModel {
        seen: Mutex<Option<SeenRequest>>,
        answer: Arc<Notify>,
    }

    #[noa_code_core::async_trait]
    impl ModelClient for FixtureModel {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'a> FnMut(&'a str) + Send),
        ) -> Result<Response, ModelError> {
            assert!(request.tools.is_empty());
            self.seen
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .send((request.system.to_owned(), request.messages.to_vec()))
                .unwrap();
            self.answer.notified().await;
            Ok(Response {
                blocks: vec![Block::Text("See **config.toml**.".into())],
                stop: StopReason::EndTurn,
                cached_input_tokens: None,
            })
        }
    }

    async fn read_snapshot(
        lines: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>,
    ) -> Snapshot {
        let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        Snapshot::read(&line).unwrap()
    }

    #[tokio::test]
    async fn attached_side_question_keeps_answering_across_connections() {
        let (seen, request) = oneshot::channel();
        let answer = Arc::new(Notify::new());
        let session = Arc::new(Session::default());
        let history = [super::super::text(
            Role::User,
            "The project uses a config file.".into(),
        )];
        let context = WorkingContext::new(&history, None);
        session.state.lock().unwrap().context = Some(Context {
            messages: context.clone(),
            system: "Fixture".into(),
            response_language_instruction: None,
            retry: crate::runtime::retry(),
            client: Arc::new(FixtureModel {
                seen: Mutex::new(Some(seen)),
                answer: answer.clone(),
            }),
            active_models: None,
        });

        let (client, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(session.clone().serve(server));
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        assert!(!read_snapshot(&mut lines).await.open);
        let question = "Where are the settings?";
        write_frame(&mut write, &Action::Ask(question.into()).wire(None))
            .await
            .unwrap();
        let pending = read_snapshot(&mut lines).await;
        assert!(pending.open);
        assert_eq!(pending.pending.as_deref(), Some(question));
        assert!(pending.exchanges.is_empty());
        let (_, sent) = request.await.unwrap();
        assert_eq!(sent[0], history[0]);
        assert_eq!(
            sent[1],
            super::super::text(Role::User, format!("Current side question: {question}"))
        );
        drop((lines, write));
        server.await.unwrap().unwrap();
        context.append(&super::super::text(
            Role::Assistant,
            "Main reply continued.".into(),
        ));

        let (client, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(session.clone().serve(server));
        let (read, write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        assert_eq!(
            read_snapshot(&mut lines).await.pending.as_deref(),
            Some(question)
        );
        drop((lines, write));
        server.await.unwrap().unwrap();

        let mut completion = session.changed.subscribe();
        answer.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), completion.changed())
            .await
            .unwrap()
            .unwrap();

        let (client, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(session.clone().serve(server));
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let completed = read_snapshot(&mut lines).await;
        assert!(completed.open);
        assert!(completed.pending.is_none());
        assert_eq!(
            completed.exchanges,
            [(question.into(), "See **config.toml**.".into())]
        );
        assert_eq!(context.snapshot().len(), 2);
        write_frame(&mut write, &Action::Dismiss.wire(None))
            .await
            .unwrap();
        assert!(!read_snapshot(&mut lines).await.open);
        write_frame(&mut write, &Action::Reopen.wire(None))
            .await
            .unwrap();
        assert_eq!(
            read_snapshot(&mut lines).await.exchanges,
            completed.exchanges
        );
        write_frame(&mut write, &Action::Clear.wire(None))
            .await
            .unwrap();
        assert!(read_snapshot(&mut lines).await.exchanges.is_empty());
        drop((lines, write));
        server.await.unwrap().unwrap();
    }
    #[tokio::test]
    async fn attached_tasks_command_opens_the_subagent_picker() {
        let session = Arc::new(Session::default());
        let (client, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(session.serve(server));
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        assert!(!read_snapshot(&mut lines).await.open);
        write_frame(&mut write, &json!({"action":"tasks"}))
            .await
            .unwrap();
        assert_eq!(
            read_snapshot(&mut lines).await.tasks,
            Some(TaskView::List(Vec::new()))
        );
        drop((lines, write));
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn attached_subagent_questions_follow_the_open_transcript_across_detach() {
        use crate::background_tasks::Spawn;
        use noa_code_core::ToolOutput;

        let (finish, run) = oneshot::channel();
        let id = "fixture-subagent".to_owned();
        let tasks = Tasks::default();
        let output = tasks.launch(
            Spawn {
                id: id.clone(),
                description: "Find the config".into(),
                name: Some("fixture".into()),
                agent_type: "reviewer".into(),
                ancestors: Vec::new(),
                depth: 1,
                limit: Some(1),
                transcript: None,
                skill: None,
            },
            move |_| {
                Box::pin(async move {
                    run.await.unwrap();
                    ToolOutput::ok("Done")
                })
            },
        );
        assert!(!output.is_error);
        let job = tasks.running_subagent(&id).unwrap();
        let child_message = super::super::text(Role::User, "Find the subagent settings.".into());
        job.seed_transcript(std::slice::from_ref(&child_message));
        let transcript = job.transcript().unwrap();

        let (seen, request) = oneshot::channel();
        let answer = Arc::new(Notify::new());
        let session = Arc::new(Session {
            tasks,
            ..Session::default()
        });
        {
            let mut state = session.state.lock().unwrap();
            state.context = Some(Context {
                messages: WorkingContext::new(
                    &[super::super::text(Role::User, "Lead task.".into())],
                    None,
                ),
                system: "Lead instructions".into(),
                response_language_instruction: Some(
                    "Use \"日本語\" as the default language for replies.".to_owned(),
                ),
                retry: crate::runtime::retry(),
                client: Arc::new(FixtureModel {
                    seen: Mutex::new(Some(seen)),
                    answer: answer.clone(),
                }),
                active_models: None,
            });
            state
                .threads
                .entry(None)
                .or_default()
                .thread
                .push("Lead question".into(), "Lead answer".into());
            state
                .threads
                .entry(Some(id.clone()))
                .or_default()
                .thread
                .push("Earlier child question".into(), "Child answer".into());
        }

        let (client, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(session.clone().serve(server));
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        assert!(read_snapshot(&mut lines).await.tasks.is_none());
        write_frame(&mut write, &Action::Tasks.wire(None))
            .await
            .unwrap();
        let Some(TaskView::List(rows)) = read_snapshot(&mut lines).await.tasks else {
            panic!("expected the subagent list");
        };
        assert_eq!(rows[0].id, id);
        write_frame(&mut write, &Action::Summary.wire(None))
            .await
            .unwrap();
        assert!(matches!(
            read_snapshot(&mut lines).await.tasks,
            Some(TaskView::Summary(text)) if text.contains(&id)
        ));
        write_frame(&mut write, &Action::Back.wire(None))
            .await
            .unwrap();
        assert!(matches!(
            read_snapshot(&mut lines).await.tasks,
            Some(TaskView::List(_))
        ));
        write_frame(&mut write, &Action::Inspect(id.clone()).wire(None))
            .await
            .unwrap();
        assert!(matches!(
            read_snapshot(&mut lines).await.tasks,
            Some(TaskView::Transcript { id: selected, text, .. })
                if selected == id && text.contains("Find the subagent settings.")
        ));
        transcript.text("Still writing.");
        assert!(matches!(
            read_snapshot(&mut lines).await.tasks,
            Some(TaskView::Transcript { text, .. }) if text.contains("Still writing.")
        ));
        write_frame(
            &mut write,
            &Action::Ask("Stale lead input".into()).wire(None),
        )
        .await
        .unwrap();
        let rejected = read_snapshot(&mut lines).await;
        assert!(!rejected.open);
        assert_eq!(
            rejected.notice.as_deref(),
            Some("The selected transcript changed.")
        );
        write_frame(
            &mut write,
            &Action::Ask("Where is it?".into()).wire(Some(&id)),
        )
        .await
        .unwrap();
        assert_eq!(
            read_snapshot(&mut lines).await.pending.as_deref(),
            Some("Where is it?")
        );
        let (system, sent) = request.await.unwrap();
        assert!(system.starts_with(super::super::SUBAGENT_SYSTEM));
        assert!(system.contains("Use \"日本語\" as the default language for replies."));
        assert_eq!(
            sent,
            [
                child_message,
                super::super::text(
                    Role::User,
                    "Earlier side question: Earlier child question".into()
                ),
                super::super::text(Role::Assistant, "Child answer".into()),
                super::super::text(Role::User, "Current side question: Where is it?".into()),
            ]
        );
        drop((lines, write));
        server.await.unwrap().unwrap();

        let mut completion = session.changed.subscribe();
        answer.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), completion.changed())
            .await
            .unwrap()
            .unwrap();
        let (client, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(session.clone().serve(server));
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let restored = read_snapshot(&mut lines).await;
        assert!(restored.open);
        assert!(
            matches!(restored.tasks, Some(TaskView::Transcript { id: selected, .. }) if selected == id)
        );
        assert_eq!(restored.exchanges.back().unwrap().1, "See **config.toml**.");
        write_frame(&mut write, &Action::Dismiss.wire(Some(&id)))
            .await
            .unwrap();
        let dismissed = read_snapshot(&mut lines).await;
        assert!(!dismissed.open);
        assert!(matches!(dismissed.tasks, Some(TaskView::Transcript { .. })));
        write_frame(&mut write, &Action::Back.wire(None))
            .await
            .unwrap();
        assert!(matches!(
            read_snapshot(&mut lines).await.tasks,
            Some(TaskView::List(_))
        ));
        write_frame(&mut write, &Action::Back.wire(None))
            .await
            .unwrap();
        assert!(read_snapshot(&mut lines).await.tasks.is_none());
        write_frame(&mut write, &Action::Reopen.wire(None))
            .await
            .unwrap();
        assert_eq!(
            read_snapshot(&mut lines).await.exchanges,
            [("Lead question".into(), "Lead answer".into())]
        );
        drop((lines, write));
        server.await.unwrap().unwrap();
        finish.send(()).unwrap();
        assert!(session.tasks.wait_for_report().await);
    }
}
