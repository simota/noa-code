use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::{
    MCP_HOOK_REQUEST, PENDING_SERVER_REQUEST_LIMIT, ServerReply, hook_request_active, next_ready,
};

pub struct ElicitationRequest {
    pub message: String,
    pub mode: ElicitationMode,
}

pub enum ElicitationMode {
    Form(Arc<ElicitationForm>),
    Url {
        url: String,
        host: String,
        id: String,
    },
}

pub struct ElicitationForm {
    schema: Value,
    validator: jsonschema::Validator,
}

impl ElicitationForm {
    pub fn schema(&self) -> &Value {
        &self.schema
    }

    pub fn validation_error(&self, response: &Value) -> Option<String> {
        self.validator.validate(response).err().map(|error| {
            if error.instance_path().as_str().is_empty() {
                error.to_string()
            } else {
                format!("{}: {error}", error.instance_path())
            }
        })
    }
}

pub enum ElicitationResponse {
    Accept(Map<String, Value>),
    Decline,
    Cancel,
}

pub enum RequiredUrlResponse {
    Wait,
    Retry,
    Decline,
    Cancel,
    Unhandled,
}

pub struct RequiredUrlPrompt {
    pub hooks_only: bool,
    pub arrived: Instant,
    turn: watch::Receiver<usize>,
    position: usize,
}

impl RequiredUrlPrompt {
    pub async fn wait_for_turn(&self) {
        self.turn
            .clone()
            .wait_for(|index| *index == self.position)
            .await
            .expect("required URL queue");
    }
}

pub struct UrlCompletions(pub(super) Vec<watch::Receiver<bool>>);

impl UrlCompletions {
    pub fn ready(&self) -> bool {
        self.0.iter().all(|signal| *signal.borrow())
    }

    pub async fn wait(mut self) -> bool {
        for signal in &mut self.0 {
            if signal.wait_for(|completed| *completed).await.is_err() {
                return false;
            }
        }
        true
    }
}

#[async_trait]
pub trait ElicitationHandler: Send + Sync {
    async fn request(&self, request: ElicitationRequest) -> ElicitationResponse;

    async fn request_round_input(&self, request: ElicitationRequest) -> ElicitationResponse {
        self.request(request).await
    }

    async fn request_task_input(&self, request: ElicitationRequest) -> ElicitationResponse {
        self.request_round_input(request).await
    }

    async fn completed(&self, _id: &str) {}

    fn responded(&self, _action: &str) {}

    async fn require_url(
        &self,
        request: ElicitationRequest,
        hooks_only: bool,
    ) -> RequiredUrlResponse {
        if hooks_only {
            return RequiredUrlResponse::Unhandled;
        }
        match self.request(request).await {
            ElicitationResponse::Accept(_) => RequiredUrlResponse::Wait,
            ElicitationResponse::Decline => RequiredUrlResponse::Decline,
            ElicitationResponse::Cancel => RequiredUrlResponse::Cancel,
        }
    }

    fn queue_required_url_prompts(&self) -> bool {
        false
    }

    async fn prompt_required_url(
        &self,
        request: ElicitationRequest,
        prompt: &RequiredUrlPrompt,
    ) -> RequiredUrlResponse {
        prompt.wait_for_turn().await;
        self.require_url(request, prompt.hooks_only).await
    }

    async fn wait_for_urls(&self, completion: UrlCompletions, _deadline: Instant) -> bool {
        completion.wait().await
    }
}

#[derive(Clone)]
pub struct ElicitationNotifications(Arc<CompletionState>);

struct CompletionState {
    handler: Arc<dyn ElicitationHandler>,
    pending: Mutex<BTreeMap<String, PendingUrl>>,
}

struct PendingUrl {
    completed: watch::Sender<bool>,
    accepted: bool,
    from_hook: bool,
}

struct UrlApproval {
    session: ElicitationNotifications,
    id: String,
    completed: watch::Receiver<bool>,
    accepted: bool,
}

pub(super) struct Delivery {
    session: ElicitationNotifications,
    action: String,
    pending: Option<UrlApproval>,
}

impl Delivery {
    pub(super) async fn sent(self) {
        self.session.0.handler.responded(&self.action);
        if let Some(pending) = self.pending {
            pending.accept().await;
        }
    }
}

impl UrlApproval {
    async fn accept(mut self) -> watch::Receiver<bool> {
        self.accepted = true;
        let completed = {
            let mut pending = self.session.0.pending.lock().expect("pending elicitations");
            let entry = pending
                .get_mut(&self.id)
                .expect("registered URL elicitation");
            entry.accepted = true;
            let observed = *entry.completed.borrow();
            if observed {
                pending.remove(&self.id)
            } else {
                None
            }
        };
        if let Some(completed) = completed {
            self.session.notify_completion(&self.id, completed).await;
        }
        self.completed.clone()
    }
}

impl Drop for UrlApproval {
    fn drop(&mut self) {
        if !self.accepted {
            self.session
                .0
                .pending
                .lock()
                .expect("pending elicitations")
                .remove(&self.id);
        }
    }
}

impl ElicitationNotifications {
    pub(super) fn new(handler: Arc<dyn ElicitationHandler>) -> Self {
        Self(Arc::new(CompletionState {
            handler,
            pending: Mutex::default(),
        }))
    }

    pub(super) async fn respond(&self, id: &Value, params: &Value) -> ServerReply {
        match self.handle(params).await {
            Some((result, pending)) => ServerReply {
                delivery: Some(Delivery {
                    session: self.clone(),
                    action: result["action"]
                        .as_str()
                        .expect("elicitation action")
                        .to_owned(),
                    pending,
                }),
                message: json!({"jsonrpc":"2.0","id":id,"result":result}),
            },
            None => ServerReply {
                message: json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"Invalid elicitation parameters"}}),
                delivery: None,
            },
        }
    }

    pub async fn receive(&self, value: &Value) {
        if value["jsonrpc"] == "2.0"
            && value.get("id").is_none()
            && value["method"] == "notifications/elicitation/complete"
            && let Some(id) = value["params"]["elicitationId"].as_str()
        {
            let completed = {
                let mut pending = self.0.pending.lock().expect("pending elicitations");
                let Some(entry) = pending.get(id) else {
                    return;
                };
                if entry.accepted {
                    pending.remove(id)
                } else {
                    entry.completed.send_replace(true);
                    None
                }
            };
            if let Some(completed) = completed {
                self.notify_completion(id, completed).await;
            }
        }
    }

    async fn notify_completion(&self, id: &str, pending: PendingUrl) {
        let notify = self.0.handler.completed(id);
        if pending.from_hook {
            MCP_HOOK_REQUEST.scope((), notify).await;
        } else {
            notify.await;
        }
        pending.completed.send_replace(true);
    }

    fn prepare(&self, id: &str) -> Option<UrlApproval> {
        use std::collections::btree_map::Entry;
        let mut pending = self.0.pending.lock().expect("pending elicitations");
        let Entry::Vacant(entry) = pending.entry(id.to_owned()) else {
            return None;
        };
        let (completed, receive) = watch::channel(false);
        entry.insert(PendingUrl {
            completed,
            accepted: false,
            from_hook: hook_request_active(),
        });
        Some(UrlApproval {
            session: self.clone(),
            id: id.to_owned(),
            completed: receive,
            accepted: false,
        })
    }

    pub(super) fn same_session(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(super) async fn fulfill(
        &self,
        requirements: &[RequiredUrl],
        hooks_only: bool,
        deadline: Instant,
    ) -> Result<bool, &'static str> {
        let arrived = Instant::now();
        let limit = if !hooks_only && self.0.handler.queue_required_url_prompts() {
            PENDING_SERVER_REQUEST_LIMIT
        } else {
            1
        };
        let (advance, current) = watch::channel(0);
        let mut urls = requirements.iter().enumerate();
        let mut answers = Vec::new();
        let mut completions = Vec::new();
        loop {
            while answers.len() < limit {
                let Some((position, url)) = urls.next() else {
                    break;
                };
                let Some(pending) = self.prepare(&url.id) else {
                    return Ok(false);
                };
                let prompt = RequiredUrlPrompt {
                    hooks_only,
                    arrived,
                    turn: current.clone(),
                    position,
                };
                answers.push(Box::pin(async move {
                    let answer = self
                        .0
                        .handler
                        .prompt_required_url(url.clone().into_request(), &prompt)
                        .await;
                    prompt.wait_for_turn().await;
                    (pending, answer)
                }));
            }
            if answers.is_empty() {
                break;
            }
            let (pending, answer) = next_ready(&mut answers).await;
            match answer {
                RequiredUrlResponse::Wait => completions.push(pending.accept().await),
                RequiredUrlResponse::Retry => {
                    pending.accept().await;
                }
                RequiredUrlResponse::Decline => return Err("MCP URL authorization was declined"),
                RequiredUrlResponse::Cancel => return Err("MCP URL authorization was cancelled"),
                RequiredUrlResponse::Unhandled => return Ok(false),
            }
            advance.send_modify(|position| *position += 1);
        }
        if !completions.is_empty()
            && !self
                .0
                .handler
                .wait_for_urls(UrlCompletions(completions), deadline)
                .await
        {
            return Err(if Instant::now() >= deadline {
                "MCP URL authorization timed out"
            } else {
                "MCP URL authorization was cancelled"
            });
        }
        Ok(true)
    }

    async fn handle(&self, params: &Value) -> Option<(Value, Option<UrlApproval>)> {
        let mode = params.get("mode").map_or(Some("form"), Value::as_str)?;
        match mode {
            "form" => {
                let request = ElicitationRequest::form(params)?;
                Some((self.answer(request, InputSource::Request).await, None))
            }
            "url" => {
                let request = RequiredUrl::parse(params)?;
                let Some(pending) = self.prepare(&request.id) else {
                    return Some((json!({"action":"cancel"}), None));
                };
                let reply = self.0.handler.request(request.into_request()).await;
                Some(match reply {
                    ElicitationResponse::Accept(_) => (json!({"action":"accept"}), Some(pending)),
                    ElicitationResponse::Decline => (json!({"action":"decline"}), None),
                    ElicitationResponse::Cancel => (json!({"action":"cancel"}), None),
                })
            }
            _ => None,
        }
    }

    pub(super) async fn answer_round(&self, request: ElicitationRequest) -> Value {
        self.answer(request, InputSource::Round).await
    }

    pub(super) async fn answer_task(&self, request: ElicitationRequest) -> Value {
        self.answer(request, InputSource::Task).await
    }

    pub(super) fn response_sent(&self, action: &str) {
        self.0.handler.responded(action);
    }

    async fn answer(&self, request: ElicitationRequest, source: InputSource) -> Value {
        let form = match &request.mode {
            ElicitationMode::Form(form) => Some(form.clone()),
            ElicitationMode::Url { .. } => None,
        };
        let response = match source {
            InputSource::Request => self.0.handler.request(request).await,
            InputSource::Round => self.0.handler.request_round_input(request).await,
            InputSource::Task => self.0.handler.request_task_input(request).await,
        };
        match (response, form) {
            (ElicitationResponse::Accept(_), None) => json!({"action":"accept"}),
            (ElicitationResponse::Accept(content), Some(form)) => {
                let content = Value::Object(content);
                if form.validator.is_valid(&content) {
                    json!({"action":"accept","content":content})
                } else {
                    json!({"action":"decline"})
                }
            }
            (ElicitationResponse::Decline, _) => json!({"action":"decline"}),
            (ElicitationResponse::Cancel, _) => json!({"action":"cancel"}),
        }
    }
}

enum InputSource {
    Request,
    Round,
    Task,
}

impl ElicitationRequest {
    fn form(params: &Value) -> Option<Self> {
        let message = params["message"].as_str()?.to_owned();
        let schema = params.get("requestedSchema")?;
        if schema["type"] != "object" {
            return None;
        }
        let form = ElicitationForm {
            schema: schema.clone(),
            validator: jsonschema::draft202012::options()
                .with_retriever(InlineSchemas)
                .should_validate_formats(true)
                .build(schema)
                .ok()?,
        };
        Some(Self {
            message,
            mode: ElicitationMode::Form(Arc::new(form)),
        })
    }

    pub(super) fn from_round(id: &str, params: &Value) -> Option<Self> {
        match params.get("mode").map_or(Some("form"), Value::as_str)? {
            "form" => Self::form(params),
            "url" => RequiredUrl::with_id(params, id).map(RequiredUrl::into_request),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(super) struct RequiredUrl {
    pub(super) url: String,
    host: String,
    id: String,
    message: String,
}

impl RequiredUrl {
    fn parse(params: &Value) -> Option<Self> {
        Self::with_id(params, params["elicitationId"].as_str()?)
    }

    fn with_id(params: &Value, id: &str) -> Option<Self> {
        if params["mode"] != "url" || id.is_empty() {
            return None;
        }
        let url = params["url"].as_str()?;
        Some(Self {
            url: url.to_owned(),
            host: url_host(url)?,
            id: id.to_owned(),
            message: params["message"].as_str()?.to_owned(),
        })
    }

    fn into_request(self) -> ElicitationRequest {
        ElicitationRequest {
            message: self.message,
            mode: ElicitationMode::Url {
                url: self.url,
                host: self.host,
                id: self.id,
            },
        }
    }

    pub(super) fn list(data: &Value) -> Option<Vec<Self>> {
        let entries = data["elicitations"]
            .as_array()?
            .iter()
            .map(Self::parse)
            .collect::<Option<Vec<_>>>()?;
        let mut ids = BTreeSet::new();
        (!entries.is_empty() && entries.iter().all(|entry| ids.insert(&entry.id)))
            .then_some(entries)
    }
}

fn url_host(url: &str) -> Option<String> {
    let parsed = jsonschema::Uri::parse(url).ok()?;
    let scheme = parsed.scheme().as_str();
    let authority = parsed.authority()?;
    let host = authority.host();
    ((scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        && !host.is_empty()
        && authority.userinfo().is_none())
    .then(|| host.to_string())
}

struct InlineSchemas;

impl jsonschema::Retrieve for InlineSchemas {
    fn retrieve(
        &self,
        _: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err("MCP elicitation schemas cannot resolve external references".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{Future, poll_fn};
    use std::io;
    use std::task::Poll;
    use std::time::Duration;
    use tokio::sync::Notify;

    struct NoRequests;

    #[async_trait]
    impl ElicitationHandler for NoRequests {
        async fn request(&self, _: ElicitationRequest) -> ElicitationResponse {
            panic!("invalid elicitation reached handler")
        }
    }

    #[derive(Default)]
    struct Deliveries(Mutex<Vec<&'static str>>);

    #[async_trait]
    impl ElicitationHandler for Deliveries {
        async fn request(&self, _: ElicitationRequest) -> ElicitationResponse {
            ElicitationResponse::Accept(Map::new())
        }

        fn responded(&self, action: &str) {
            assert_eq!(action, "accept");
            self.0.lock().unwrap().push("response");
        }

        async fn completed(&self, id: &str) {
            assert_eq!(id, "browser");
            self.0.lock().unwrap().push("completion");
        }
    }

    #[tokio::test]
    async fn url_notification_waits_for_the_response_to_be_sent_successfully() {
        let handler = Arc::new(Deliveries::default());
        let connection = ElicitationNotifications::new(handler.clone());
        let request = json!({"mode":"url","message":"Connect","url":"https://example.test/connect","elicitationId":"browser"});
        let complete = json!({"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":"browser"}});

        let response = connection.respond(&json!(1), &request).await;
        connection.receive(&complete).await;
        let failure = response
            .send_with(|_| async { Err(io::ErrorKind::BrokenPipe.into()) })
            .await
            .unwrap_err();
        assert_eq!(failure.kind(), io::ErrorKind::BrokenPipe);
        connection.receive(&complete).await;
        assert!(handler.0.lock().unwrap().is_empty());

        let response = connection.respond(&json!(2), &request).await;
        connection.receive(&complete).await;
        response
            .send_with(|message| async move {
                assert_eq!(message["result"], json!({"action":"accept"}));
                Ok(())
            })
            .await
            .unwrap();
        connection.receive(&complete).await;
        assert_eq!(*handler.0.lock().unwrap(), ["response", "completion"]);
    }

    #[derive(Default)]
    struct QueuedUrls {
        arrived: Mutex<Vec<(String, Instant)>>,
        completed: Mutex<Vec<String>>,
        first: Notify,
        second: Notify,
    }

    #[async_trait]
    impl ElicitationHandler for QueuedUrls {
        async fn request(&self, _: ElicitationRequest) -> ElicitationResponse {
            panic!("expected a required URL")
        }

        fn queue_required_url_prompts(&self) -> bool {
            true
        }

        async fn prompt_required_url(
            &self,
            request: ElicitationRequest,
            prompt: &RequiredUrlPrompt,
        ) -> RequiredUrlResponse {
            let ElicitationMode::Url { id, .. } = request.mode else {
                panic!("expected URL mode");
            };
            let consent = if id == "first" {
                &self.first
            } else {
                &self.second
            };
            self.arrived.lock().unwrap().push((id, prompt.arrived));
            prompt.wait_for_turn().await;
            consent.notified().await;
            RequiredUrlResponse::Wait
        }

        async fn completed(&self, id: &str) {
            self.completed.lock().unwrap().push(id.to_owned());
        }
    }

    #[tokio::test]
    async fn a_required_url_batch_arrives_together_and_releases_completion_after_each_consent() {
        let handler = Arc::new(QueuedUrls::default());
        let session = ElicitationNotifications::new(handler.clone());
        let urls = RequiredUrl::list(&json!({"elicitations":[
            {"mode":"url","url":"https://example.test/first","message":"First","elicitationId":"first"},
            {"mode":"url","url":"https://example.test/second","message":"Second","elicitationId":"second"}
        ]}))
        .unwrap();
        let authorization = session.fulfill(&urls, false, Instant::now() + Duration::from_secs(1));
        tokio::pin!(authorization);
        assert!(
            poll_fn(|cx| Poll::Ready(authorization.as_mut().poll(cx)))
                .await
                .is_pending()
        );

        let arrived = handler.arrived.lock().unwrap().clone();
        assert_eq!(arrived.len(), 2);
        assert_eq!(arrived[0].0, "first");
        assert_eq!(arrived[1], ("second".into(), arrived[0].1));
        for id in ["second", "first"] {
            session.receive(&json!({"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":id}})).await;
        }
        assert!(handler.completed.lock().unwrap().is_empty());
        handler.first.notify_one();
        assert!(
            poll_fn(|cx| Poll::Ready(authorization.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        assert_eq!(*handler.completed.lock().unwrap(), ["first"]);
        handler.second.notify_one();
        assert!(authorization.await.unwrap());
        assert_eq!(*handler.completed.lock().unwrap(), ["first", "second"]);
    }

    #[tokio::test]
    async fn invalid_modes_addresses_and_external_form_schemas_never_reach_the_handler() {
        let session = ElicitationNotifications::new(Arc::new(NoRequests));
        for params in [
            json!({"mode":"url","message":"Open an external page","url":"https://example.test"}),
            json!({"mode":"url","message":"Open a file","url":"file:///tmp/fixture","elicitationId":"one"}),
            json!({"mode":"url","message":"Open a page","url":"https://name@example.test/","elicitationId":"two"}),
            json!({"mode":"custom","message":"Answer a question"}),
            json!({"message":"Fill out a form","requestedSchema":{"type":"object","$ref":"https://example.test/schema"}}),
        ] {
            assert_eq!(
                session.respond(&json!(17), &params).await.message,
                json!({"jsonrpc":"2.0","id":17,"error":{"code":-32602,"message":"Invalid elicitation parameters"}}),
            );
        }
    }
}
