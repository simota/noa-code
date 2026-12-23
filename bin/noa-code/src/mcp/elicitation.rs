use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use noa_code_core::async_trait;
use noa_code_tools::mcp::{
    ElicitationHandler, ElicitationMode, ElicitationRequest, ElicitationResponse,
    RequiredUrlPrompt, RequiredUrlResponse, RunningTool, UrlCompletions,
};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use crate::sdk_hooks::{self, ElicitationCallbacks};
use crate::settings::DirectorySettings;
use crate::tui::notification_channel::{NotificationChannel, PendingNotification};

use super::sdk::Host;

mod terminal;
pub(super) use terminal::open_url;

pub(crate) const EVENT: &str = "Elicitation";
pub(crate) const RESULT: &str = "ElicitationResult";

tokio::task_local! {
    static TERMINAL: Option<Terminal>;
    static TASK_QUESTION: Arc<TaskQuestion>;
}

pub(crate) struct TaskQuestion {
    call: RunningTool,
    deferred: Mutex<Option<oneshot::Sender<()>>>,
}

impl TaskQuestion {
    pub(crate) fn new(call: RunningTool) -> Arc<Self> {
        Arc::new(Self {
            call,
            deferred: Mutex::default(),
        })
    }

    pub(crate) async fn scope<F: Future>(self: Arc<Self>, work: F) -> F::Output {
        TASK_QUESTION.scope(self, work).await
    }

    fn current() -> Option<Arc<Self>> {
        TASK_QUESTION
            .try_with(|question| {
                question
                    .call
                    .is_background_server_task()
                    .then(|| question.clone())
            })
            .ok()
            .flatten()
    }

    pub(crate) fn is_deferred(&self) -> bool {
        self.deferred
            .lock()
            .expect("deferred MCP question")
            .is_some()
    }

    pub(crate) fn reopen(&self) -> bool {
        self.deferred
            .lock()
            .expect("deferred MCP question")
            .take()
            .is_some_and(|sender| sender.send(()).is_ok())
    }

    async fn wait_to_reopen(&self) {
        let (sender, response) = oneshot::channel();
        *self.deferred.lock().expect("deferred MCP question") = Some(sender);
        let _waiting = DeferredQuestion(self);
        eprintln!("MCP question deferred. Open /tasks to answer.");
        let _ = response.await;
    }
}

struct DeferredQuestion<'a>(&'a TaskQuestion);

impl Drop for DeferredQuestion<'_> {
    fn drop(&mut self) {
        self.0
            .deferred
            .lock()
            .expect("deferred MCP question")
            .take();
    }
}

#[derive(Clone, Copy)]
struct Terminal {
    rich: bool,
    channel: NotificationChannel,
}

pub(crate) async fn with_terminal<F: Future>(
    rich: Option<bool>,
    channel: NotificationChannel,
    work: F,
) -> F::Output {
    let terminal = rich.map(|rich| Terminal { rich, channel });
    TERMINAL.scope(terminal, work).await
}

pub(crate) fn retain_terminal<F: Future>(work: F) -> impl Future<Output = F::Output> {
    let terminal = TERMINAL.try_with(|terminal| *terminal).ok().flatten();
    TERMINAL.scope(terminal, work)
}

pub(super) fn handler(
    directories: Weak<DirectorySettings>,
    server: String,
    cwd: PathBuf,
    host: Option<Host>,
    cancel_unanswered: bool,
) -> Arc<dyn ElicitationHandler> {
    Arc::new(Handler {
        directories,
        server,
        cwd,
        host,
        cancel_unanswered,
    })
}

struct Handler {
    directories: Weak<DirectorySettings>,
    server: String,
    cwd: PathBuf,
    host: Option<Host>,
    cancel_unanswered: bool,
}

#[async_trait]
impl ElicitationHandler for Handler {
    async fn request(&self, request: ElicitationRequest) -> ElicitationResponse {
        self.answer(request, PromptSource::Request)
            .await
            .map_or(ElicitationResponse::Decline, |answer| answer.response)
    }

    async fn request_round_input(&self, request: ElicitationRequest) -> ElicitationResponse {
        self.round_answer(request, None).await
    }

    async fn request_task_input(&self, request: ElicitationRequest) -> ElicitationResponse {
        let question = TaskQuestion::current();
        self.round_answer(request, question.as_deref()).await
    }

    fn queue_required_url_prompts(&self) -> bool {
        TERMINAL.try_with(Option::is_some).unwrap_or(false)
            && self
                .host
                .as_ref()
                .and_then(Host::elicitation_callbacks)
                .is_none()
    }

    async fn prompt_required_url(
        &self,
        request: ElicitationRequest,
        prompt: &RequiredUrlPrompt,
    ) -> RequiredUrlResponse {
        match self.answer(request, PromptSource::Required(prompt)).await {
            None => RequiredUrlResponse::Unhandled,
            Some(answer) => match answer.response {
                ElicitationResponse::Accept(_) if answer.from_hook => RequiredUrlResponse::Retry,
                ElicitationResponse::Accept(_) => RequiredUrlResponse::Wait,
                ElicitationResponse::Decline => RequiredUrlResponse::Decline,
                ElicitationResponse::Cancel => RequiredUrlResponse::Cancel,
            },
        }
    }

    async fn wait_for_urls(&self, completion: UrlCompletions, deadline: Instant) -> bool {
        if let Some(terminal) = TERMINAL.try_with(|terminal| *terminal).ok().flatten() {
            terminal::wait_for_urls(completion, deadline, terminal.rich).await
        } else {
            completion.wait().await
        }
    }

    async fn completed(&self, id: &str) {
        let Some(directories) = self.directories.upgrade() else {
            return;
        };
        let session = directories.notify_hook(
            &self.cwd,
            "elicitation_complete",
            format!(
                "MCP server {:?} confirmed elicitation {id} complete",
                self.server
            ),
        );
        let Some(host) = &self.host else {
            return;
        };
        let Some(session) = session else {
            return;
        };
        let mut event = json!({
            "type":"system", "subtype":"elicitation_complete",
            "mcp_server_name":self.server, "elicitation_id":id,
        });
        if let Err(error) = crate::print_output::identify_event(&session, &mut event) {
            eprintln!("Cannot identify elicitation event: {error}");
            return;
        }
        host.event(event);
        host.flush().await;
    }

    fn responded(&self, action: &str) {
        if let Some(directories) = self.directories.upgrade() {
            let _ = directories.notify_hook(
                &self.cwd,
                "elicitation_response",
                format!("MCP elicitation response to {:?}: {action}", self.server),
            );
        }
    }
}

struct Answer {
    response: ElicitationResponse,
    from_hook: bool,
}

enum PromptSource<'a> {
    Request,
    Required(&'a RequiredUrlPrompt),
    Task(&'a TaskQuestion),
}

impl Handler {
    async fn round_answer(
        &self,
        request: ElicitationRequest,
        question: Option<&TaskQuestion>,
    ) -> ElicitationResponse {
        let url = matches!(request.mode, ElicitationMode::Url { .. });
        let source = question.map_or(PromptSource::Request, PromptSource::Task);
        let Some(answer) = self.answer(request, source).await else {
            return ElicitationResponse::Decline;
        };
        if url
            && !answer.from_hook
            && matches!(answer.response, ElicitationResponse::Accept(_))
            && self
                .host
                .as_ref()
                .and_then(Host::elicitation_callbacks)
                .is_none()
            && let Some(terminal) = TERMINAL.try_with(|terminal| *terminal).ok().flatten()
            && !terminal::read_url_retry(terminal.rich, question).await
        {
            return ElicitationResponse::Cancel;
        }
        answer.response
    }

    async fn answer(
        &self,
        request: ElicitationRequest,
        source: PromptSource<'_>,
    ) -> Option<Answer> {
        let Some(directories) = self.directories.upgrade() else {
            return Some(Answer {
                response: ElicitationResponse::Cancel,
                from_hook: false,
            });
        };
        answer_request(
            &directories,
            &self.server,
            &self.cwd,
            self.host.as_ref(),
            request,
            source,
            self.cancel_unanswered,
        )
        .await
    }
}

async fn answer_request(
    directories: &DirectorySettings,
    server: &str,
    cwd: &Path,
    host: Option<&Host>,
    request: ElicitationRequest,
    source: PromptSource<'_>,
    cancel_unanswered: bool,
) -> Option<Answer> {
    let (required, question) = match source {
        PromptSource::Request => (None, None),
        PromptSource::Required(prompt) => (Some(prompt), None),
        PromptSource::Task(question) => (None, Some(question)),
    };
    let arrived = required.map_or_else(Instant::now, |prompt| prompt.arrived);
    let sdk = host.and_then(|host| {
        host.elicitation_callbacks()
            .map(|callbacks| (host, callbacks))
    });
    let mut common = directories.start_input(cwd);
    common["mcp_server_name"] = json!(server);
    let (mode, key, detail) = match &request.mode {
        ElicitationMode::Form(form) => ("form", "requested_schema", form.schema().clone()),
        ElicitationMode::Url { url, id, .. } => {
            common["elicitation_id"] = json!(id);
            ("url", "url", json!(url))
        }
    };
    common["mode"] = json!(mode);
    let mut prompt = json!({"mcp_server_name":server,"mode":mode,"message":request.message});
    prompt[key] = detail;
    if let Some(id) = common.get("elicitation_id") {
        prompt["elicitation_id"] = id.clone();
    }
    let mut input = common.clone();
    input
        .as_object_mut()
        .expect("common hook input")
        .extend(prompt.as_object().expect("elicitation prompt").clone());
    input["hook_event_name"] = json!(EVENT);
    if let Some(answer) = hook_response(directories, server, cwd, EVENT, &input, sdk.as_ref()).await
    {
        return Some(Answer {
            response: answer,
            from_hook: true,
        });
    }
    if required.is_some_and(|prompt| prompt.hooks_only) {
        return None;
    }

    let (answer, open_url) = match sdk.as_ref() {
        _ if cancel_unanswered => (ElicitationResponse::Cancel, false),
        Some((host, _)) => {
            prompt["subtype"] = json!("elicitation");
            let deadline = directories.dialog_deadline();
            let Some(answer) = sdk_answer(host, prompt, mode, deadline).await else {
                return Some(Answer {
                    response: ElicitationResponse::Cancel,
                    from_hook: false,
                });
            };
            (answer, false)
        }
        None => {
            let terminal = TERMINAL.try_with(|terminal| *terminal).ok().flatten()?;
            let kind = match request.mode {
                ElicitationMode::Form(_) => "elicitation_dialog",
                ElicitationMode::Url { .. } => "elicitation_url_dialog",
            };
            let answer = async {
                if let Some(prompt) = required {
                    prompt.wait_for_turn().await;
                }
                terminal::prompt(server, &request, terminal.rich, question).await
            };
            let answer = if let Some(notice) =
                PendingNotification::new(directories, kind, terminal.channel)
            {
                crate::tui::with_idle_notification(
                    answer,
                    crate::tui::wait_for_idle_dialog(arrived, Duration::from_secs(6)),
                    || {
                        notice.send(
                            directories,
                            cwd,
                            terminal.channel,
                            &format!("MCP server {server:?} is waiting for your response"),
                        );
                    },
                )
                .await
            } else {
                answer.await
            };
            let open_url = matches!(answer, ElicitationResponse::Accept(_));
            (answer, open_url)
        }
    };

    common["hook_event_name"] = json!(RESULT);
    let action = match &answer {
        ElicitationResponse::Accept(content) => {
            if mode == "form" {
                common["content"] = json!(content);
            }
            "accept"
        }
        ElicitationResponse::Decline => "decline",
        ElicitationResponse::Cancel => "cancel",
    };
    common["action"] = json!(action);
    let answer = hook_response(directories, server, cwd, RESULT, &common, sdk.as_ref())
        .await
        .unwrap_or(answer);
    if open_url
        && matches!(answer, ElicitationResponse::Accept(_))
        && let ElicitationMode::Url { url, .. } = request.mode
    {
        terminal::open_url(&url);
    }
    Some(Answer {
        response: answer,
        from_hook: false,
    })
}

async fn sdk_answer(
    host: &Host,
    prompt: Value,
    mode: &str,
    deadline: Option<Duration>,
) -> Option<ElicitationResponse> {
    let mut reply = match host.request_dialog(prompt, deadline).await {
        Ok(reply) => reply,
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            return Some(ElicitationResponse::Cancel);
        }
        Err(_) => return None,
    };
    if mode == "url"
        && let Some(fields) = reply.as_object_mut()
    {
        fields.remove("content");
    }
    decode_answer(reply, None)
}

async fn hook_response(
    directories: &DirectorySettings,
    server: &str,
    cwd: &Path,
    event: &'static str,
    input: &Value,
    sdk: Option<&(&Host, ElicitationCallbacks)>,
) -> Option<ElicitationResponse> {
    let serialized = format!("{input}\n");
    let hook_tool = noa_code_tools::mcp::hook_request_active();
    let commands = directories
        .turn_hooks(event, server)
        .filter(|hook| hook.enabled() && !(hook_tool && hook.is_mcp_tool()));
    let commands = futures_util::future::join_all(commands.map(|hook| {
        let input = serialized.as_bytes();
        async move {
            match hook
                .command_event(cwd, input, event, |output| {
                    sdk_hooks::valid_output(event, output)
                })
                .await
            {
                Ok(output) => Some(output),
                Err(_) if hook.blocks_on_failure() => Some(json!({"decision":"block"})),
                Err(_) => None,
            }
        }
    }));
    let callbacks = async {
        if let Some((host, callbacks)) = sdk.filter(|_| !directories.hooks_disabled()) {
            callbacks.outputs(event, server, host, input).await
        } else {
            Vec::new()
        }
    };
    let (commands, callbacks) = tokio::join!(commands, callbacks);
    let original = input.get("content").and_then(Value::as_object);
    let answers = commands
        .into_iter()
        .flatten()
        .chain(callbacks)
        .filter_map(|output| hook_answer(output, original));
    let mut response = None;
    for answer in answers {
        if matches!(answer, ElicitationResponse::Decline) {
            return Some(answer);
        }
        response.get_or_insert(answer);
    }
    response
}

pub(crate) fn valid_specific_output(specific: &Value) -> bool {
    specific
        .get("action")
        .is_none_or(|action| matches!(action.as_str(), Some("accept" | "decline" | "cancel")))
        && specific.get("content").is_none_or(Value::is_object)
}

fn hook_answer(
    mut output: Value,
    original: Option<&Map<String, Value>>,
) -> Option<ElicitationResponse> {
    if output["async"] == true {
        return None;
    }
    if output["decision"] == "block" {
        return Some(ElicitationResponse::Decline);
    }
    decode_answer(output["hookSpecificOutput"].take(), original)
}

fn decode_answer(
    mut output: Value,
    original: Option<&Map<String, Value>>,
) -> Option<ElicitationResponse> {
    if !valid_specific_output(&output) {
        return None;
    }
    match output["action"].as_str()? {
        "accept" => Some(ElicitationResponse::Accept(
            output["content"]
                .as_object_mut()
                .map(std::mem::take)
                .or_else(|| original.cloned())
                .unwrap_or_default(),
        )),
        "decline" => Some(ElicitationResponse::Decline),
        "cancel" => Some(ElicitationResponse::Cancel),
        _ => None,
    }
}
