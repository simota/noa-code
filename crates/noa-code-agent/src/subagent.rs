use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use noa_code_core::{
    PlanDraftCheckpoint, Tool, ToolContext, ToolOutput, ToolSearchCatalog, ToolSpec,
};
use serde_json::{Value, json};

pub type Delegation = Pin<Box<dyn Future<Output = ToolOutput> + Send>>;

pub struct DelegatedTask {
    pub agent: String,
    pub agent_was_explicit: bool,
    pub description: String,
    pub name: Option<String>,
    pub prompt: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub worktree: bool,
    pub background: bool,
}

impl DelegatedTask {
    pub fn parse(
        input: &Value,
        default_agent: bool,
        model_override: bool,
    ) -> Result<Self, ToolOutput> {
        let invalid =
            || ToolOutput::error("Agent expects a description and a nonempty task prompt.");
        let Some(input) = input.as_object() else {
            return Err(invalid());
        };
        let text = |key: &str| {
            input
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        };
        for (key, value) in input {
            match key.as_str() {
                "run_in_background" if value.is_boolean() => {}
                "isolation" if text(key) == Some("worktree") => {}
                "description" | "prompt" | "subagent_type" | "model" | "name"
                    if text(key).is_some() => {}
                "effort"
                    if matches!(text(key), Some("low" | "medium" | "high" | "xhigh" | "max")) => {}
                _ => return Err(invalid()),
            }
        }
        let (Some(description), Some(prompt)) = (text("description"), text("prompt")) else {
            return Err(invalid());
        };
        let Some(agent) =
            text("subagent_type").or_else(|| default_agent.then_some("general-purpose"))
        else {
            return Err(ToolOutput::error("subagent_type is required"));
        };
        Ok(Self {
            agent: agent.into(),
            agent_was_explicit: text("subagent_type").is_some(),
            description: description.into(),
            name: text("name").map(str::to_owned),
            prompt: prompt.into(),
            model: text("model").filter(|_| model_override).map(str::to_owned),
            effort: text("effort").map(str::to_owned),
            worktree: text("isolation").is_some(),
            background: input
                .get("run_in_background")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    pub fn permission_input(&self) -> Value {
        let mut input = json!({
            "subagent_type": self.agent,
            "description": self.description,
            "prompt": self.prompt,
            "run_in_background": self.background,
        });
        for (key, value) in [
            ("name", self.name.as_deref()),
            ("effort", self.effort.as_deref()),
            ("model", self.model.as_deref()),
            ("isolation", self.worktree.then_some("worktree")),
        ] {
            if let Some(value) = value {
                input[key] = json!(value);
            }
        }
        input
    }
}

pub struct Delegate<F> {
    available: Box<dyn Fn() -> bool + Send + Sync>,
    types: Box<dyn Fn() -> (String, bool) + Send + Sync>,
    model_override: bool,
    team_mode: bool,
    run: F,
}

impl<F> Delegate<F> {
    pub fn new(description: String, default_agent: bool, model_override: bool, run: F) -> Self {
        Self::with_catalog(
            || true,
            move || (description.clone(), default_agent),
            model_override,
            run,
        )
    }

    pub fn with_catalog(
        available: impl Fn() -> bool + Send + Sync + 'static,
        types: impl Fn() -> (String, bool) + Send + Sync + 'static,
        model_override: bool,
        run: F,
    ) -> Self {
        Self {
            available: Box::new(available),
            types: Box::new(types),
            model_override,
            team_mode: false,
            run,
        }
    }

    pub fn with_team_mode(mut self, enabled: bool) -> Self {
        self.team_mode = enabled;
        self
    }
}

#[async_trait]
impl<F> Tool for Delegate<F>
where
    F: Fn(DelegatedTask, PathBuf) -> Delegation + Send + Sync,
{
    fn available(&self) -> bool {
        (self.available)()
    }

    fn spec(&self) -> ToolSpec {
        let (description, default_agent) = (self.types)();
        let required = if default_agent {
            vec!["description", "prompt"]
        } else {
            vec!["description", "prompt", "subagent_type"]
        };
        let name_help = if self.team_mode {
            "Provide a name to start a teammate that stays available for SendMessage after reporting."
        } else {
            "Optional name to address this subagent with SendMessage"
        };
        let mut properties = json!({
            "description": {"type": "string", "description": "Short summary of the task"},
            "prompt": {"type": "string", "minLength": 1},
            "subagent_type": {"type": "string", "description": "Omit to use general-purpose, if available"},
            "name": {"type":"string", "description":name_help},
            "effort": {"enum":["low","medium","high","xhigh","max"]},
            "isolation": {"enum":["worktree"], "description":"Run in a separate Git worktree"},
            "run_in_background": {"type": "boolean", "default":false}
        });
        if self.model_override {
            properties["model"] = json!({"type": "string"});
        }
        ToolSpec {
            name: "Agent".into(),
            description: format!(
                "Delegate one task in a separate conversation. Set run_in_background to continue while it works. \
                 Provide a self-contained prompt, including any necessary context. \
                 Available agent types:\n{description}"
            ),
            input_schema: json!({
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false
            }),
        }
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        let default_agent = input.get("subagent_type").is_none() && (self.types)().1;
        match DelegatedTask::parse(&input, default_agent, self.model_override) {
            Ok(task) => (self.run)(task, cx.cwd.clone()).await,
            Err(error) => error,
        }
    }
}

pub struct StopTask<F>(pub F);

#[async_trait]
impl<F> Tool for StopTask<F>
where
    F: Fn(&str) -> ToolOutput + Send + Sync,
{
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "TaskStop".into(),
            description: "Request cancellation of a running background task by ID or name.".into(),
            input_schema: json!({
                "type":"object",
                "properties":{"task_id":{"type":"string","minLength":1}},
                "required":["task_id"],
                "additionalProperties":false
            }),
        }
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        match input
            .as_object()
            .filter(|object| object.len() == 1)
            .and_then(|object| object.get("task_id"))
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
        {
            Some(id) => (self.0)(id),
            None => ToolOutput::error("TaskStop requires a task_id."),
        }
    }
}

pub struct AgentMessage {
    pub to: String,
    pub body: AgentMessageBody,
    summary: Option<String>,
}

pub enum AgentMessageBody {
    Text(String),
    ShutdownRequest {
        reason: Option<String>,
    },
    ShutdownResponse {
        request_id: String,
        approve: bool,
        reason: Option<String>,
    },
    PlanApprovalResponse {
        request_id: String,
        approve: bool,
        reason: Option<String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TeamMessageRole {
    Lead,
    Teammate,
}

impl AgentMessage {
    pub fn parse(input: &Value) -> Result<Self, ToolOutput> {
        let Some(input) = input.as_object().filter(|object| {
            object.iter().all(|(key, value)| match key.as_str() {
                "to" | "summary" => value.is_string(),
                "message" => value.is_string() || value.is_object(),
                _ => false,
            })
        }) else {
            return Err(ToolOutput::error(
                "SendMessage expects to, a message, and an optional summary.",
            ));
        };
        let Some(to) = input.get("to").and_then(nonempty_text) else {
            return Err(ToolOutput::error("SendMessage requires a recipient."));
        };
        let body = input.get("message").and_then(AgentMessageBody::parse).ok_or_else(|| {
            ToolOutput::error("SendMessage requires nonempty text or a valid team protocol message. A refusal requires a reason.")
        })?;
        Ok(Self {
            to: to.to_owned(),
            body,
            summary: input
                .get("summary")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }

    pub fn permission_input(&self) -> Value {
        let mut input = json!({"to": self.to, "message": self.body.to_value()});
        if let Some(summary) = &self.summary {
            input["summary"] = json!(summary);
        }
        input
    }

    pub fn check_team_role(&self, role: Option<TeamMessageRole>) -> Result<(), ToolOutput> {
        match (&self.body, role) {
            (AgentMessageBody::Text(_), _)
            | (AgentMessageBody::ShutdownRequest { .. }, Some(TeamMessageRole::Lead))
            | (AgentMessageBody::PlanApprovalResponse { .. }, Some(TeamMessageRole::Lead))
            | (AgentMessageBody::ShutdownResponse { .. }, Some(TeamMessageRole::Teammate)) => {
                Ok(())
            }
            _ => Err(ToolOutput::error(
                "Only the team lead can review a plan or request a shutdown. Only a teammate can respond to a shutdown request.",
            )),
        }
    }
}

fn nonempty_text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

impl AgentMessageBody {
    fn parse(value: &Value) -> Option<Self> {
        if let Some(text) = nonempty_text(value) {
            return Some(Self::Text(text.to_owned()));
        }
        let fields = value.as_object()?;
        let reason = match fields.get("reason") {
            Some(value) => Some(nonempty_text(value)?.to_owned()),
            None => None,
        };
        match fields.get("type")?.as_str()? {
            "shutdown_request"
                if fields
                    .keys()
                    .all(|key| matches!(key.as_str(), "type" | "reason")) =>
            {
                Some(Self::ShutdownRequest { reason })
            }
            kind @ ("shutdown_response" | "plan_approval_response")
                if fields.keys().all(|key| {
                    matches!(key.as_str(), "type" | "request_id" | "approve" | "reason")
                }) =>
            {
                let request_id = nonempty_text(fields.get("request_id")?)?.to_owned();
                let approve = fields.get("approve")?.as_bool()?;
                (approve || reason.is_some()).then_some(match kind {
                    "shutdown_response" => Self::ShutdownResponse {
                        request_id,
                        approve,
                        reason,
                    },
                    _ => Self::PlanApprovalResponse {
                        request_id,
                        approve,
                        reason,
                    },
                })
            }
            _ => None,
        }
    }

    fn to_value(&self) -> Value {
        let (mut value, reason) = match self {
            Self::Text(text) => return json!(text),
            Self::ShutdownRequest { reason } => (json!({"type":"shutdown_request"}), reason),
            Self::ShutdownResponse {
                request_id,
                approve,
                reason,
            } => (
                json!({"type":"shutdown_response","request_id":request_id,"approve":approve}),
                reason,
            ),
            Self::PlanApprovalResponse {
                request_id,
                approve,
                reason,
            } => (
                json!({"type":"plan_approval_response","request_id":request_id,"approve":approve}),
                reason,
            ),
        };
        if let Some(reason) = reason {
            value["reason"] = json!(reason);
        }
        value
    }
}

pub struct SendMessage<F> {
    send: F,
    team_role: Option<TeamMessageRole>,
}

impl<F> SendMessage<F> {
    pub fn new(send: F, team_role: Option<TeamMessageRole>) -> Self {
        Self { send, team_role }
    }
}

fn team_response_schema(kind: &str) -> Value {
    json!({
        "type":"object",
        "properties":{
            "type":{"const":kind},"request_id":{"type":"string","minLength":1},
            "approve":{"type":"boolean"},"reason":{"type":"string","minLength":1}
        },
        "required":["type","request_id","approve"],"additionalProperties":false,
        "if":{"properties":{"approve":{"const":false}}},"then":{"required":["reason"]}
    })
}

#[async_trait]
impl<F> Tool for SendMessage<F>
where
    F: Fn(AgentMessage) -> Delegation + Send + Sync,
{
    fn spec(&self) -> ToolSpec {
        let text = json!({"type":"string","minLength":1});
        let (description, protocol) = match self.team_role {
            Some(TeamMessageRole::Lead) => (
                "Send a message to a teammate or subagent by ID or name. Use shutdown_request to ask a teammate to stop. To approve or revise a teammate's plan, send a plan_approval_response with its request_id. Include a reason when requesting revisions.",
                vec![
                    json!({
                        "type":"object",
                        "properties":{"type":{"const":"shutdown_request"},"reason":{"type":"string","minLength":1}},
                        "required":["type"],"additionalProperties":false
                    }),
                    team_response_schema("plan_approval_response"),
                ],
            ),
            Some(TeamMessageRole::Teammate) => (
                "Send a message to the team lead, a teammate, or a subagent. To respond to a shutdown request, send a shutdown_response to team-lead with the request_id from the request and an approve decision. Include a reason when declining.",
                vec![team_response_schema("shutdown_response")],
            ),
            None => (
                "Send a message to a delegated subagent by agent ID or name. A running subagent receives it during its work. A finished subagent resumes with its previous conversation.",
                Vec::new(),
            ),
        };
        let message = if protocol.is_empty() {
            text
        } else {
            json!({"oneOf": std::iter::once(text).chain(protocol).collect::<Vec<_>>()})
        };
        ToolSpec {
            name: "SendMessage".into(),
            description: description.into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "to": {"type":"string","minLength":1},
                    "message": message,
                    "summary": {"type":"string","description":"Optional short preview of the message"}
                },
                "required": ["to", "message"],
                "additionalProperties": false
            }),
        }
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        match AgentMessage::parse(&input).and_then(|message| {
            message.check_team_role(self.team_role)?;
            Ok(message)
        }) {
            Ok(message) => (self.send)(message).await,
            Err(error) => error,
        }
    }
}

#[derive(Clone)]
pub struct SharedTool(Arc<dyn Tool>, Option<Arc<dyn Fn() -> bool + Send + Sync>>);

impl From<Box<dyn Tool>> for SharedTool {
    fn from(tool: Box<dyn Tool>) -> Self {
        Self(tool.into(), None)
    }
}

impl From<Arc<dyn Tool>> for SharedTool {
    fn from(tool: Arc<dyn Tool>) -> Self {
        Self(tool, None)
    }
}

impl SharedTool {
    pub fn available_when(self, condition: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(self), Some(Arc::new(condition)))
    }
}

#[async_trait]
impl Tool for SharedTool {
    fn shared_tool(&self) -> Option<Arc<dyn Tool>> {
        Some(Arc::new(self.clone()))
    }

    fn spec(&self) -> ToolSpec {
        self.0.spec()
    }

    fn tool_search_catalog(&self) -> Option<ToolSearchCatalog<'_>> {
        self.0.tool_search_catalog()
    }

    fn result_char_limit(&self, output: &ToolOutput) -> usize {
        self.0.result_char_limit(output)
    }

    fn available(&self) -> bool {
        self.1.as_ref().is_none_or(|condition| condition()) && self.0.available()
    }

    fn requires_serial_execution(&self) -> bool {
        self.0.requires_serial_execution()
    }

    fn interruptible(&self) -> bool {
        self.0.interruptible()
    }

    fn must_be_called_alone(&self) -> bool {
        self.0.must_be_called_alone()
    }

    fn final_answer(&self, input: &Value) -> Option<Value> {
        self.0.final_answer(input)
    }

    async fn context_after_compaction(&self, cx: &ToolContext) -> Vec<String> {
        self.0.context_after_compaction(cx).await
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        self.0.run(input, cx).await
    }

    async fn run_with_file_access(
        &self,
        input: Value,
        cx: &ToolContext,
    ) -> (ToolOutput, Option<PathBuf>) {
        self.0.run_with_file_access(input, cx).await
    }

    async fn run_serial(
        &self,
        input: Value,
        cx: &ToolContext,
        report_file_access: bool,
        checkpoint: &mut PlanDraftCheckpoint<'_>,
    ) -> (ToolOutput, Option<PathBuf>) {
        self.0
            .run_serial(input, cx, report_file_access, checkpoint)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn only_the_lead_can_send_a_plan_approval_response() {
        let input = json!({
            "to":"researcher","message":{
                "type":"plan_approval_response","request_id":"request-1","approve":false,"reason":"Add tests"
            }
        });
        let message = AgentMessage::parse(&input).unwrap();
        assert!(message.check_team_role(Some(TeamMessageRole::Lead)).is_ok());
        assert!(
            message
                .check_team_role(Some(TeamMessageRole::Teammate))
                .is_err()
        );
        assert!(message.check_team_role(None).is_err());
        assert_eq!(message.permission_input(), input);
        assert!(AgentMessage::parse(&json!({
            "to":"researcher","message":{"type":"plan_approval_response","request_id":"request-1","approve":false}
        })).is_err());
    }

    #[test]
    fn teammate_shutdown_messages_survive_permission_review() {
        for input in [
            json!({"to":"researcher","message":{"type":"shutdown_request","reason":"Review done"}}),
            json!({"to":"team-lead","message":{
                "type":"shutdown_response","request_id":"request-1","approve":false,"reason":"Still testing"
            }}),
            json!({"to":"team-lead","message":{
                "type":"shutdown_response","request_id":"request-1","approve":true
            }}),
        ] {
            assert_eq!(
                AgentMessage::parse(&input).unwrap().permission_input(),
                input
            );
        }
    }

    #[tokio::test]
    async fn sending_a_message_checks_the_recipient_and_accepts_only_text() {
        let tool = SendMessage::new(
            |message: AgentMessage| {
                Box::pin(async move {
                    let AgentMessageBody::Text(text) = message.body else {
                        panic!("an ordinary subagent should receive plain text only");
                    };
                    ToolOutput::ok(format!("{} received {text}", message.to))
                }) as Delegation
            },
            None,
        );
        let cx = ToolContext {
            cwd: "/fixture".into(),
        };
        assert_eq!(
            tool.run(
                json!({
                    "to":"reviewer", "message":"Review this file.", "summary":"Review file"
                }),
                &cx
            )
            .await,
            ToolOutput::ok("reviewer received Review this file.")
        );
        for invalid in [
            json!({"to":" ", "message":"Review."}),
            json!({"to":"reviewer", "message":"\n"}),
            json!({"to":"reviewer", "message":{"type":"shutdown_request"}}),
            json!({"to":"reviewer", "message":"Review.", "type":"user"}),
        ] {
            assert!(tool.run(invalid, &cx).await.is_error);
        }
    }

    #[tokio::test]
    async fn delegating_passes_the_task_in_the_workspace_and_accepts_background_execution() {
        let tool = Delegate::new(
            "review: Inspect code.".into(),
            false,
            true,
            |task: DelegatedTask, cwd: PathBuf| {
                Box::pin(async move {
                    assert_eq!(cwd, Path::new("/fixture"));
                    assert_eq!(task.agent, "review");
                    assert_eq!(task.prompt, "Inspect input.rs");
                    assert_eq!(task.effort.as_deref(), Some("low"));
                    assert!(task.worktree);
                    assert!(task.background);
                    assert_eq!(task.description, "Review input");
                    ToolOutput::ok("Found one issue")
                }) as Delegation
            },
        );
        let cx = ToolContext {
            cwd: "/fixture".into(),
        };
        let result = tool.run(json!({
            "subagent_type":"review","description":"Review input","prompt":"Inspect input.rs","effort":"low","isolation":"worktree","run_in_background":true
        }), &cx).await;
        assert_eq!(result, ToolOutput::ok("Found one issue"));
        assert_eq!(
            tool.run(
                json!({
                    "description":"Review input","prompt":"Inspect input.rs"
                }),
                &cx
            )
            .await,
            ToolOutput::error("subagent_type is required")
        );
        let result = tool.run(json!({
            "description":"Review input","prompt":"Inspect input.rs","run_in_background":"true"
        }), &cx).await;
        assert!(result.is_error);
    }
}
