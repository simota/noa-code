use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use noa_code_agent::{AgentMessage, AgentMessageBody, DelegatedTask, InstructionSources};
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use noa_code_tools::{
    ContextFiles, ForkedSkill, PermissionMode, ProtectedPaths, StructuredOutput,
    session_tools_with_file_feedback,
};
use serde_json::{Value, json};

use crate::agent_profiles::{Catalog, Delegator, Followups, SkillRunner, authorize_message};
use crate::background_tasks::Tasks;
use crate::model_controls::Controls;
use crate::providers::Backend;
use crate::settings::{DirectorySettings, InstructionSettings, Settings};

use super::tools::APPROVE;

pub(super) const NAME: &str = "Agent";
pub(super) const LIST: &str = "ListAgents";
pub(super) const MESSAGE: &str = "SendMessage";
const DRAFT: &str = "https://json-schema.org/draft/2020-12/schema";

static LIST_SCHEMA: LazyLock<StructuredOutput> = LazyLock::new(|| {
    StructuredOutput::new(
        r#"{
        "type":"object",
        "properties":{
            "channel":{"type":"string","maxLength":256},
            "q":{"type":"string","maxLength":256},
            "cursor":{"type":"string","maxLength":256}
        },
        "additionalProperties":false
    }"#,
    )
    .expect("ListAgents schema")
});

static MESSAGE_SCHEMA: LazyLock<StructuredOutput> = LazyLock::new(|| {
    StructuredOutput::new(
        r#"{
        "type":"object",
        "properties":{
            "to":{"type":"string","maxLength":300,"pattern":"^[^\\n\\r]*$"},
            "summary":{"type":"string"},
            "message":{"type":"string","default":""},
            "notify_when_idle":{"type":"boolean"}
        },
        "required":["to"],
        "additionalProperties":false
    }"#,
    )
    .expect("SendMessage schema")
});

static SCHEMA: LazyLock<StructuredOutput> = LazyLock::new(|| {
    StructuredOutput::new(r#"{
        "type":"object",
        "properties":{
            "description":{"type":"string","description":"Short description of the delegated task."},
            "prompt":{"type":"string","description":"Self-contained instructions for the subagent."},
            "subagent_type":{"type":"string"},
            "model":{"type":"string","enum":["sonnet","opus","haiku","fable"]},
            "effort":{"type":"string","enum":["low","medium","high","xhigh","max"]},
            "name":{"type":"string","pattern":"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$"},
            "team_name":{"type":"string"},
            "mode":{"type":"string","enum":["acceptEdits","auto","bypassPermissions","default","dontAsk","plan"]},
            "isolation":{"type":"string","enum":["worktree","remote"]}
        },
        "required":["description","prompt"],
        "additionalProperties":false
    }"#).expect("Agent schema")
});

pub(super) struct AgentRuntime {
    pub(super) catalog: Arc<Catalog>,
    pub(super) files: ContextFiles,
    pub(super) settings: Settings,
    pub(super) directories: Arc<DirectorySettings>,
    pub(super) mode: PermissionMode,
    pub(super) protected: ProtectedPaths,
    pub(super) tasks: Tasks,
    pub(super) trusted: bool,
    pub(super) followups: Followups,
    pub(super) jobs: Arc<Mutex<BTreeMap<String, PathBuf>>>,
}

enum StartupError {
    Gateway(String),
    Setup(String),
}

impl AgentRuntime {
    pub(super) fn bind_forks(self: &Arc<Self>) -> ContextFiles {
        let setup = self.clone();
        self.files.clone().with_fork_handler(move |skill, cwd| {
            let setup = setup.clone();
            Box::pin(async move { setup.fork(skill, cwd).await })
        })
    }

    async fn fork(&self, mut skill: ForkedSkill, cwd: PathBuf) -> ToolOutput {
        if let Err(error) = self
            .settings
            .permissions
            .authorize_agent(&skill.agent, APPROVE)
        {
            return error;
        }
        if !self.catalog.refresh(&[]).contains_key(&skill.agent) {
            skill.agent = "general-purpose".into();
            if let Err(error) = self
                .settings
                .permissions
                .authorize_agent(&skill.agent, APPROVE)
            {
                return error;
            }
        }
        let id = match new_id() {
            Ok(value) => value,
            Err(error) => return error,
        };
        match self.runner(&cwd) {
            Ok(runner) => runner.run_exported(skill, cwd, id).await,
            Err(StartupError::Gateway(error)) => {
                ToolOutput::ok(error).with_response(json!({"agentId":id}))
            }
            Err(StartupError::Setup(error)) => ToolOutput::error(error),
        }
    }

    fn runner(&self, cwd: &Path) -> Result<SkillRunner, StartupError> {
        let settings = &self.settings;
        let backend = Backend::Anthropic;
        let mut api = backend
            .api_for(Some(settings))
            .map_err(StartupError::Gateway)?;
        backend.configure_request(&mut api, settings);
        let model = settings
            .model()
            .and_then(|model| backend.model(model))
            .map_err(StartupError::Setup)?;
        let base_effort = settings.default_model_effort(&model, "high");
        let effort = settings.effort(&model, None, &base_effort);
        let instructions = InstructionSettings::new(
            cwd,
            None,
            settings,
            InstructionSources::ALL,
            self.trusted,
            Some(false),
        )
        .map_err(StartupError::Setup)?;
        let primary_instructions = instructions.primary().map_err(StartupError::Setup)?;
        let controls = Controls::new(settings, None, None, None);
        let (mut tools, _) = session_tools_with_file_feedback(
            self.mode,
            APPROVE,
            self.protected.clone(),
            settings.permissions.clone(),
            None,
            None,
        );
        if self.trusted {
            tools.push(self.files.skill_tool());
        }
        let selection = crate::tool_selection::Selection::defaults();
        let mcp = crate::mcp::Connections::for_agent_profiles(
            cwd,
            settings,
            &self.directories,
            self.mode,
            &selection,
            APPROVE,
        );
        Ok(SkillRunner::standalone(
            Delegator {
                mcp: Some(mcp),
                catalog: self.catalog.clone(),
                backend,
                api,
                model: Arc::new(RwLock::new((model, effort))),
                settings: settings.clone(),
                compaction: controls.compaction,
                thinking: settings.thinking_config(),
                approve: APPROVE,
                system_update: settings.directories.system_update.clone(),
                primary_instructions,
                file_instructions: instructions.file_instructions(),
                max_turns: 100,
                permissions: self.mode,
                protected: self.protected.clone(),
                verification: None,
                context_files: self.files.clone(),
                language_servers: crate::lsp::Servers::default(),
                appendix: String::new(),
                interactive: false,
                live_background: false,
                background_worker: false,
                selection,
                cwd: cwd.to_owned(),
                background: self.tasks.clone(),
                shutdown: None,
                shell_background: None,
                monitor_timeout_ms: None,
            },
            tools,
        ))
    }
}

fn new_id() -> Result<String, ToolOutput> {
    let uuid = crate::managed_sessions::random_session_id()
        .map_err(|error| ToolOutput::error(format!("Cannot allocate a subagent ID: {error}")))?;
    let suffix: String = uuid.chars().filter(|ch| *ch != '-').take(16).collect();
    Ok(format!("a{suffix}"))
}

pub(super) struct Agent(pub(super) Arc<AgentRuntime>);

#[async_trait]
impl Tool for Agent {
    fn spec(&self) -> ToolSpec {
        let mut input_schema = SCHEMA.spec().input_schema;
        input_schema["$schema"] = json!(DRAFT);
        ToolSpec {
            name: NAME.into(),
            description: "Delegate one task to a subagent with a separate context.".into(),
            input_schema,
        }
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        let Value::Object(mut arguments) = input else {
            return ToolOutput::rejected("Agent expects an argument object.");
        };
        let schema = SCHEMA.spec().input_schema;
        arguments.retain(|name, _| schema["properties"].get(name).is_some());
        let input = match SCHEMA.validate(Value::Object(arguments)) {
            Ok(input) => input,
            Err(error) => {
                return ToolOutput::rejected(format!(
                    "Tool Agent arguments failed schema validation: {error}"
                ));
            }
        };
        let text = |name: &str| input[name].as_str();
        let kind = text("subagent_type").unwrap_or("general-purpose");
        let runtime = &self.0;
        let rules = &runtime.settings.permissions;
        if let Err(error) = rules.authorize_agent(kind, APPROVE) {
            return error;
        }
        let profiles = runtime.catalog.refresh(&[]);
        let Some(profile) = profiles.get(kind).filter(|_| kind != "fork") else {
            let names = profiles
                .keys()
                .map(String::as_str)
                .filter(|name| *name != "fork" && rules.permits_agent(name))
                .collect::<Vec<_>>()
                .join(", ");
            return ToolOutput::error(format!(
                "Agent type '{kind}' not found. Available agents: {names}"
            ));
        };
        let isolation = text("isolation");
        if (isolation.is_some() || profile.isolation.as_deref() == Some("worktree"))
            && !runtime.trusted
        {
            return ToolOutput::rejected("No worktree made: this repository isn't trusted.");
        }
        if isolation == Some("remote") {
            return ToolOutput::error(
                "Remote subagent isolation is unavailable in this MCP server.",
            );
        }
        let task = DelegatedTask {
            agent: kind.into(),
            agent_was_explicit: text("subagent_type").is_some(),
            description: text("description")
                .expect("validated Agent description")
                .to_owned(),
            prompt: text("prompt").expect("validated Agent prompt").to_owned(),
            name: text("name").map(str::to_owned),
            model: text("model")
                .filter(|_| !runtime.settings.forces_subagent_model())
                .map(str::to_owned),
            effort: text("effort").map(str::to_owned),
            worktree: isolation == Some("worktree"),
            background: false,
        };
        let id = match new_id() {
            Ok(value) => value,
            Err(error) => return error,
        };
        match runtime.runner(&cx.cwd) {
            Ok(runner) => {
                runner
                    .run_exported_agent(task, cx.cwd.clone(), id, runtime.followups.clone())
                    .await
            }
            Err(StartupError::Gateway(error)) => ToolOutput::error(format!(
                "Agent terminated early due to an API error: {error}"
            )),
            Err(StartupError::Setup(error)) => ToolOutput::error(error),
        }
    }
}

pub(super) struct ListAgents(pub(super) Arc<AgentRuntime>);

#[async_trait]
impl Tool for ListAgents {
    fn spec(&self) -> ToolSpec {
        let mut input_schema = LIST_SCHEMA.spec().input_schema;
        input_schema["$schema"] = json!(DRAFT);
        ToolSpec {
            name: LIST.into(),
            description: "List the subagents that you can address with SendMessage.".into(),
            input_schema,
        }
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        if let Err(error) =
            self.0
                .settings
                .permissions
                .authorize_named_tool(LIST, "list reachable agents", APPROVE)
        {
            return error;
        }
        let input = match LIST_SCHEMA.validate(input) {
            Ok(input) => input,
            Err(error) => return validation_failure(LIST, error),
        };
        if input["cursor"]
            .as_str()
            .is_some_and(|cursor| !cursor.trim().is_empty())
        {
            let invalid = "(that cursor is not valid: this session did not issue it, or it has expired — no agents were looked up; call again with no cursor to list them from the start)";
            return ToolOutput::ok("").with_response(json!({
                "listing":invalid, "sections":[], "notes":[{"kind":"cursor_not_valid","text":invalid}],
            }));
        }
        let contacts = self.0.followups.contacts();
        if contacts.is_empty() {
            return ToolOutput::ok("").with_response(json!({
                "listing":"No reachable agents.", "sections":[], "notes":[],
            }));
        }
        let mut listing = String::from("Subagents");
        let mut rows = Vec::with_capacity(contacts.len());
        for contact in &contacts {
            let label = contact.name.as_deref().unwrap_or(&contact.id);
            let description = contact
                .description
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            listing.push_str(&format!("\n- {label} [{}] — {description}", contact.id));
            rows.push(json!({
                "name":label, "ref":contact.id, "kind":"subagent", "description":description,
            }));
        }
        ToolOutput::ok("").with_response(json!({
            "listing":listing, "sections":[{"kind":"subagents","rows":rows}], "notes":[],
        }))
    }
}

pub(super) struct MessageAgent(pub(super) Arc<AgentRuntime>);

#[async_trait]
impl Tool for MessageAgent {
    fn spec(&self) -> ToolSpec {
        let mut input_schema = MESSAGE_SCHEMA.spec().input_schema;
        input_schema["$schema"] = json!(DRAFT);
        input_schema["required"] = json!(["to", "message"]);
        input_schema["properties"]["summary"]["maxLength"] = json!(200);
        ToolSpec {
            name: MESSAGE.into(),
            description: "Send a message to a subagent by name or ID and resume its conversation."
                .into(),
            input_schema,
        }
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        let input = match MESSAGE_SCHEMA.validate(input) {
            Ok(input) => input,
            Err(error) => return validation_failure(MESSAGE, error),
        };
        let to = input["to"]
            .as_str()
            .expect("validated SendMessage recipient");
        let text = input["message"].as_str().unwrap_or_default();
        if to.trim().is_empty() {
            return ToolOutput::rejected("Tool SendMessage input is invalid: to must not be empty");
        }
        if to.contains('@') {
            return ToolOutput::rejected(
                "Tool SendMessage input is invalid: to must be a bare teammate name — there is only one team per session",
            );
        }
        let idle = input["notify_when_idle"] == true;
        if text.trim().is_empty() && !idle {
            return ToolOutput::rejected(
                "Tool SendMessage input is invalid: message must not be empty",
            );
        }
        let runtime = &self.0;
        let mut body = json!({"to":to, "message":text});
        if let Some(summary) = input["summary"].as_str() {
            body["summary"] = json!(summary.chars().take(200).collect::<String>());
        }
        let rules = &runtime.settings.permissions;
        let (target, message) = if text.trim().is_empty() {
            if let Err(error) = rules.authorize_send_message(APPROVE, &body).await {
                return error;
            }
            (to.to_owned(), String::new())
        } else {
            let message = match AgentMessage::parse(&body) {
                Ok(message) => message,
                Err(error) => return error,
            };
            match authorize_message(rules, APPROVE, message).await {
                Ok(AgentMessage {
                    to,
                    body: AgentMessageBody::Text(text),
                    ..
                }) => (to, text),
                Ok(_) => {
                    return ToolOutput::rejected(
                        "SendMessage requires plain text in this session.",
                    );
                }
                Err(error) => return error,
            }
        };
        if target.trim().eq_ignore_ascii_case("main") {
            return ToolOutput::ok("").with_response(json!({
                "success":false,
                "message":"You are the main conversation — \"main\" addresses you. Send to a named agent instead.",
            }));
        }
        let contacts = runtime.followups.contacts();
        let mut matches = contacts.into_iter().filter(|contact| {
            contact.id == target
                || contact.name.as_deref() == Some(target.as_str())
                || contact
                    .name
                    .as_ref()
                    .is_some_and(|name| target == format!("{name} [{}]", contact.id))
        });
        let Some(contact) = matches.next() else {
            return ToolOutput::ok("").with_response(json!({
                "success":false,
                "message":format!("No agent named '{target}' is reachable.\nUse ListAgents to see everyone you can message."),
                "display":format!("Not sent — no agent named '{target}' is reachable."),
            }));
        };
        if matches.next().is_some() {
            return ToolOutput::ok("").with_response(json!({
                "success":false,
                "message":format!("Multiple agents are named '{target}'. Use ListAgents to find the agent ID."),
                "display":format!("Not sent — multiple agents are named '{target}'."),
            }));
        }
        if idle {
            return ToolOutput::rejected("Idle notices are only available for other sessions.");
        }
        let runner = match runtime.runner(&cx.cwd) {
            Ok(runner) => runner,
            Err(StartupError::Gateway(error) | StartupError::Setup(error)) => {
                return ToolOutput::error(error);
            }
        };
        let id = contact.id.clone();
        let outcome = runner
            .resume_exported_agent(runtime.followups.clone(), contact, message, |id| {
                let mut jobs = runtime.jobs.lock().expect("MCP worktree jobs");
                jobs.retain(|id, _| runtime.tasks.task_is_running(id));
                jobs.insert(id.to_owned(), cx.cwd.clone());
            })
            .await;
        if outcome.is_error {
            return outcome;
        }
        let result = outcome.bounded(noa_code_core::TOOL_RESULT_MAX_CHARS);
        ToolOutput::ok("").with_response(json!({
            "success":true,
            "message":result.content,
            "display":format!("Message sent to {target}."),
            "agentId":id,
        }))
    }
}

fn validation_failure(name: &str, error: String) -> ToolOutput {
    ToolOutput::rejected(format!(
        "Tool {name} arguments failed schema validation: {error}"
    ))
}
