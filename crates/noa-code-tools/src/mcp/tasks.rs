use std::collections::{BTreeSet, VecDeque};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::time::Duration;

use noa_code_core::ToolOutput;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::background::TaskStop;
use super::round_trip::InputRequests;
use super::{
    CallFailure, ElicitationNotifications, PENDING_SERVER_REQUEST_LIMIT, RequestOrigin, RpcError,
    RunningTool, Server, ServerTask, TaskMode, WireRequest, env_millis, stopped_tool_call, timeout,
    tool_idle_timeout, wait_for_deadline,
};

pub(super) const CAPABILITY: &str = "io.modelcontextprotocol/tasks";

pub(super) fn task_id(value: &Value) -> Option<&str> {
    value["taskId"].as_str().filter(|id| valid_task_id(id))
}

pub(super) fn valid_task_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 1024 && id.bytes().all(|byte| byte.is_ascii_graphic())
}

pub(super) enum TaskStatus {
    Working,
    InputRequired,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        match value["status"].as_str()? {
            "working" => Some(Self::Working),
            "input_required" => Some(Self::InputRequired),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

pub(super) async fn track(
    server: &Server,
    id: &str,
    mode: TaskMode,
    deadline: Instant,
) -> Result<Value, CallFailure> {
    let call = RunningTool::current().expect("MCP task call");
    let background = mode == TaskMode::Background;
    let tracker = Tracker {
        server,
        id,
        deadline: (!background).then_some(deadline),
        idle: (!background)
            .then(|| {
                tool_idle_timeout(
                    server.connector.reconnect_mode(),
                    server.tool_timeout,
                    env_millis("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT"),
                )
            })
            .flatten(),
        call,
    };
    match tracker.run(background).await {
        Ok(result) => Ok(result),
        Err(failure) => {
            if tracker.call.stop_reason() == Some(TaskStop::Cancel)
                || tracker.call.stop_reason().is_none() && failure.cancel
            {
                tracker.cancel().await;
            }
            Err(failure.cause)
        }
    }
}

struct Tracker<'a> {
    server: &'a Server,
    id: &'a str,
    deadline: Option<Instant>,
    idle: Option<Duration>,
    call: RunningTool,
}

struct TrackingFailure {
    cause: CallFailure,
    cancel: bool,
}

type TaskResponse = Pin<Box<dyn Future<Output = Value> + Send>>;

#[derive(Default)]
struct TaskInputs {
    pending: VecDeque<(String, TaskResponse)>,
    ready: Map<String, Value>,
    sent: BTreeSet<String>,
}

impl TaskInputs {
    fn refresh(
        &mut self,
        inputs: &Map<String, Value>,
        tracker: &Tracker<'_>,
    ) -> Result<(), TrackingFailure> {
        let active = self
            .pending
            .pop_front()
            .filter(|(id, _)| inputs.contains_key(id));
        self.ready.retain(|id, _| inputs.contains_key(id));
        let available = PENDING_SERVER_REQUEST_LIMIT
            - self.sent.len()
            - self.ready.len()
            - usize::from(active.is_some());
        let requests = InputRequests::parse(
            inputs
                .iter()
                .filter(|(id, _)| !self.sent.contains(*id))
                .filter(|(id, _)| {
                    !self.ready.contains_key(*id)
                        && active.as_ref().is_none_or(|(active, _)| active != *id)
                })
                .take(available),
            tracker
                .server
                .elicitation
                .as_ref()
                .filter(|_| tracker.server.interactive)
                .map(|handler| ElicitationNotifications::new(handler.clone())),
            tracker.server.roots.clone(),
        )
        .map_err(|message| TrackingFailure::tool(message, true))?;
        self.pending.clear();
        self.pending.extend(active);
        self.pending
            .extend(requests.into_task_responses().map(|(id, answer)| {
                let call = tracker.call.clone();
                let answer: TaskResponse = Box::pin(async move {
                    let _waiting = call.waiting_for_input();
                    answer.await
                });
                (id, answer)
            }));
        Ok(())
    }

    async fn collect(&mut self) {
        while let Some((id, answer)) = self.pending.front_mut() {
            let result = answer.await;
            self.ready.insert(id.clone(), result);
            self.pending.pop_front();
        }
        if self.ready.is_empty() {
            std::future::pending().await
        }
    }

    fn discard_outstanding(&mut self) {
        self.pending.clear();
        self.ready.clear();
    }
}

impl TrackingFailure {
    fn tool(message: &str, cancel: bool) -> Self {
        Self {
            cause: CallFailure::Tool(ToolOutput::error(message)),
            cancel,
        }
    }
}

impl From<io::Error> for TrackingFailure {
    fn from(error: io::Error) -> Self {
        Self {
            cancel: error.kind() == io::ErrorKind::TimedOut,
            cause: CallFailure::Transport(error),
        }
    }
}

impl Tracker<'_> {
    async fn run(&self, background: bool) -> Result<Value, TrackingFailure> {
        self.wait(
            self.call.server_accepted(
                ServerTask {
                    server: self.server.name.clone(),
                    id: self.id.to_owned(),
                    connection: self.server.task_identity(),
                },
                background,
            ),
            self.deadline,
        )
        .await?;
        let mut next_poll = Instant::now();
        let mut unavailable_since = None;
        let mut input = TaskInputs::default();
        loop {
            let activity_deadline = self.deadline_with(self.idle);
            let wait = self.wait(tokio::time::sleep_until(next_poll), activity_deadline);
            tokio::pin!(wait);
            tokio::select! {
                biased;
                waited = &mut wait => waited?,
                () = input.collect() => {
                    if unavailable_since.is_some() {
                        wait.await?;
                    } else {
                        input.sent.extend(input.ready.keys().cloned());
                        self.submit(std::mem::take(&mut input.ready)).await?;
                        continue;
                    }
                }
            }
            let poll = self.request(
                "tasks/get",
                json!({"taskId":self.id}),
                activity_deadline,
                None,
            );
            tokio::pin!(poll);
            let response = tokio::select! {
                biased;
                result = &mut poll => result,
                () = input.collect() => poll.await,
            };
            let mut value = match response {
                Ok(Ok(value)) => value,
                result
                    if background
                        && !self.server.closed()
                        && !self.is_stopping()
                        && result
                            .as_ref()
                            .err()
                            .is_none_or(|error| error.kind() != io::ErrorKind::InvalidData) =>
                {
                    let started = *unavailable_since.get_or_insert_with(Instant::now);
                    let left = Duration::from_secs(300).saturating_sub(started.elapsed());
                    if left.is_zero() {
                        return Err(TrackingFailure::tool(
                            "MCP task status is unavailable. Outcome unknown.",
                            false,
                        ));
                    }
                    let message = if matches!(result, Ok(Err(RpcError::Other(-32602)))) {
                        "The server rejected this task's ID; asking again…"
                    } else if self
                        .server
                        .needs_authentication
                        .load(super::AtomicOrdering::Relaxed)
                    {
                        "The MCP server requires sign-in; retrying…"
                    } else {
                        "MCP task status is unavailable; retrying…"
                    };
                    self.call.report_task_status(Some(message));
                    next_poll = Instant::now() + Duration::from_secs(2).min(left);
                    continue;
                }
                Ok(Err(error)) => {
                    return Err(TrackingFailure {
                        cause: error.tool_failure(),
                        cancel: false,
                    });
                }
                Err(error) => return Err(error.into()),
            };
            unavailable_since = None;
            let status = TaskStatus::parse(&value)
                .filter(|_| value["resultType"] == "complete" && task_id(&value) == Some(self.id))
                .ok_or_else(|| {
                    TrackingFailure::tool("MCP server returned an invalid task status", true)
                })?;
            let message = value["statusMessage"].as_str();
            self.call.report_task_status(message);
            match status {
                TaskStatus::Working => input.discard_outstanding(),
                TaskStatus::InputRequired => {
                    let inputs = value["inputRequests"].as_object().ok_or_else(|| {
                        TrackingFailure::tool("MCP task inputRequests must be an object", true)
                    })?;
                    input.refresh(inputs, self)?;
                }
                TaskStatus::Completed if value["result"].is_object() => {
                    return Ok(value["result"].take());
                }
                TaskStatus::Completed => {
                    return Err(TrackingFailure::tool(
                        "MCP server returned a completed task without a tool result",
                        false,
                    ));
                }
                TaskStatus::Failed => {
                    return Err(TrackingFailure::tool(
                        value["error"]["message"]
                            .as_str()
                            .or(message)
                            .unwrap_or("Task failed"),
                        false,
                    ));
                }
                TaskStatus::Cancelled => {
                    return Err(TrackingFailure::tool(
                        message.unwrap_or("Task was cancelled by the server"),
                        false,
                    ));
                }
            }
            next_poll = Instant::now() + poll_interval(&value);
        }
    }

    async fn submit(&self, responses: Map<String, Value>) -> Result<(), TrackingFailure> {
        match self
            .request(
                "tasks/update",
                json!({"taskId":self.id,"inputResponses":responses}),
                self.deadline_with(self.idle),
                None,
            )
            .await?
        {
            Ok(value) if value["resultType"] == "complete" => Ok(()),
            _ => Err(TrackingFailure::tool(
                "MCP server did not acknowledge task input",
                true,
            )),
        }
    }

    async fn request(
        &self,
        method: &'static str,
        params: Value,
        deadline: Option<Instant>,
        origin: Option<RequestOrigin<'_>>,
    ) -> io::Result<Result<Value, RpcError>> {
        let mut request = WireRequest::new(method, params, None);
        request.tasks = true;
        let limit = Instant::now() + timeout("MCP_TIMEOUT", 30_000);
        request.task_deadline = Some(deadline.map_or(limit, |deadline| deadline.min(limit)));
        self.server.request_once(&request, None, None, origin).await
    }

    async fn cancel(&self) {
        let limit = Duration::from_secs(1);
        let _ = tokio::time::timeout(
            limit,
            self.request(
                "tasks/cancel",
                json!({"taskId":self.id}),
                Some(Instant::now() + limit),
                Some(RequestOrigin::Connected),
            ),
        )
        .await;
    }

    async fn wait<T>(
        &self,
        work: impl Future<Output = T>,
        deadline: Option<Instant>,
    ) -> io::Result<T> {
        tokio::select! {
            biased;
            _ = self.call.until_stopped() => Err(stopped_tool_call()),
            _ = wait_for_deadline(deadline) => Err(io::Error::new(io::ErrorKind::TimedOut, "MCP task timed out")),
            result = work => Ok(result),
        }
    }

    fn deadline_with(&self, idle: Option<Duration>) -> Option<Instant> {
        self.deadline
            .into_iter()
            .chain(idle.map(|idle| Instant::now() + idle))
            .min()
    }

    fn is_stopping(&self) -> bool {
        self.call.stop_reason().is_some()
    }
}

fn poll_interval(value: &Value) -> Duration {
    Duration::from_millis(
        value["pollIntervalMs"]
            .as_f64()
            .map_or(2000, |ms| ms.clamp(250.0, 30_000.0) as u64),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_handles_and_poll_intervals_are_bounded() {
        for id in [
            "",
            "has space",
            "contains\nnewline",
            "日本",
            &"x".repeat(1025),
        ] {
            assert!(task_id(&json!({"taskId":id})).is_none(), "{id:?}");
        }
        let longest = "x".repeat(1024);
        assert_eq!(task_id(&json!({"taskId":longest})), Some(longest.as_str()));
        for (input, expected) in [
            (Value::Null, 2000),
            (json!(-1), 250),
            (json!(750), 750),
            (json!(45_000), 30_000),
        ] {
            assert_eq!(
                poll_interval(&json!({"pollIntervalMs":input})).as_millis(),
                expected
            );
        }
    }
}
