use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noa_code_agent::{
    Agent, BatchToolCall, HookFeedback, Interrupt, Observer, Retry, StopCheck, StopFailure,
    TOOL_HOOK_STOPPED, ToolInterceptor, ToolInvocation, ToolPreparation,
};
use noa_code_core::async_trait;
use noa_code_core::{
    Block, Message, ModelClient, ModelError, Provider, Request, Response, Role, StopReason,
    ToolContext, ToolDisposition, ToolOutput,
};
use noa_code_tools::{
    ApprovalCountdown, ApprovalRequest, ClaudePermissionMode, PermissionMode, PermissionRules,
    ProtectedPaths, hooks,
};
use serde_json::{Map, Value, json};

use super::output::{event, valid_terminal_hook_sequence};
use super::permission::{AskOptions, USER_DECLINED};
use super::subagent::new_subagent_context;
use super::*;
use crate::auto_permission::Classifier;
use crate::mcp::sdk::Outbound;
use crate::settings::DirectorySettings;
use crate::tui::approval_choices;
use crate::{background_tasks, mcp, permission_controls};

mod auto_bash;
mod auto_context;
mod auto_fallback;
mod auto_git_commits;
mod auto_git_history;
mod auto_permissions;
mod auto_review;
mod command_tool_hooks;
mod model_hooks;
mod permission_request;
mod registration;
mod task_callbacks;
mod turn;

pub(super) struct HookTestClient {
    pub(super) replies: Mutex<VecDeque<Response>>,
    pub(super) requests: Arc<Mutex<Vec<Vec<Message>>>>,
}

#[async_trait]
impl ModelClient for HookTestClient {
    async fn send(
        &self,
        request: &Request<'_>,
        _: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        self.requests
            .lock()
            .unwrap()
            .push(request.messages.to_vec());
        Ok(self.replies.lock().unwrap().pop_front().unwrap())
    }
}

pub(super) fn auto_test_session(
    cwd: &Path,
    replies: impl IntoIterator<Item = (&'static str, StopReason)>,
) -> ToolHooks {
    let mut hooks = configured_tool_hooks(
        cwd,
        json!({
            "permissions":{"allow":["Bash(printf preapproved)"]},
            "hooks":{"PermissionDenied":[{"matcher":"Bash","hooks":[
                {"type":"command","command":"true"}
            ]}]}
        }),
    );
    hooks
        .session
        .permissions
        .restore_session(Some(ClaudePermissionMode::Auto), None)
        .unwrap();
    hooks.session.print = true;
    hooks.session.auto_classifier = Some(Classifier::new(
        Box::new(HookTestClient {
            replies: Mutex::new(
                replies
                    .into_iter()
                    .map(|(text, stop)| Response {
                        blocks: vec![Block::Text(text.into())],
                        stop,
                        cached_input_tokens: None,
                    })
                    .collect(),
            ),
            requests: Arc::default(),
        }),
        "classifier-fixture".into(),
        hooks.session.background.clone(),
        crate::settings::Settings::default().auto_mode_policy(None),
    ));
    hooks
}

pub(super) const CLASSIFIER_DENY: &str =
    r#"{"decision":"deny","reason":"Fixture requires review"}"#;

pub(super) const CLASSIFIER_ALLOW: &str = r#"{"decision":"allow"}"#;

pub(super) fn classifier_context_test_agent(
    cwd: &Path,
    hooks: &ToolHooks,
    replies: impl IntoIterator<Item = Response>,
    requests: &Arc<Mutex<Vec<Vec<Message>>>>,
) -> Agent {
    Agent {
        client: Box::new(HookTestClient {
            replies: Mutex::new(replies.into_iter().collect()),
            requests: requests.clone(),
        }),
        fallback: None,
        tools: noa_code_tools::default_tools_with_permissions(
            PermissionMode::WorkspaceWrite,
            |_| false,
            ProtectedPaths::default(),
            hooks.session.rules.clone(),
        ),
        system: String::new(),
        system_update: Arc::default(),
        file_instructions: None,
        cx: ToolContext { cwd: cwd.into() },
        additional_directories: Vec::new(),
        max_turns: 5,
        retry: Retry::new(|duration| Box::pin(tokio::time::sleep(duration))),
    }
}

pub(super) fn classifier_context_test_text(text: &str) -> Response {
    Response {
        blocks: vec![Block::Text(text.into())],
        stop: StopReason::EndTurn,
        cached_input_tokens: None,
    }
}

pub(super) fn classifier_context_test_call(id: &str, name: &str, input: Value) -> Response {
    Response {
        blocks: vec![Block::ToolCall {
            id: id.into(),
            name: name.into(),
            input,
        }],
        stop: StopReason::ToolUse,
        cached_input_tokens: None,
    }
}

pub(super) async fn run_auto_test_shell(hooks: &ToolHooks, id: &str, command: &str) -> ToolOutput {
    let tools = noa_code_tools::default_tools_with_permissions(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
        hooks.session.rules.clone(),
    );
    let shell = tools
        .iter()
        .find(|tool| tool.spec().name == "bash")
        .unwrap();
    run_test_tool(hooks, id, shell.as_ref(), json!({"command":command})).await
}

pub(super) async fn run_test_tool(
    hooks: &ToolHooks,
    id: &str,
    tool: &dyn noa_code_core::Tool,
    input: Value,
) -> ToolOutput {
    let spec = tool.spec();
    let context = ToolContext {
        cwd: hooks.session.cwd.clone(),
    };
    let invocation = || ToolInvocation {
        id,
        spec: &spec,
        input: &input,
        batch_size: 1,
    };
    let preparation = hooks.prepare(invocation(), None).await;
    let work = async { (tool.run(input.clone(), &context).await, None) };
    tokio::time::timeout(
        Duration::from_secs(2),
        hooks.run(invocation(), &preparation, None, Box::pin(work)),
    )
    .await
    .expect("tool run did not resolve")
    .0
}

pub(super) fn amend_test_repository(cwd: &Path) -> impl Fn(&[&str]) + '_ {
    let git = move |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(cwd)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    git(&["commit", "--allow-empty", "-qm", "preexisting"]);
    git
}

pub(super) fn amend_test_session(
    cwd: &Path,
    requests: &Arc<Mutex<Vec<Vec<Message>>>>,
    replies: impl IntoIterator<Item = &'static str>,
) -> ToolHooks {
    let mut hooks = auto_test_session(cwd, []);
    hooks.session.auto_classifier = Some(Classifier::new(
        Box::new(HookTestClient {
            replies: Mutex::new(
                replies
                    .into_iter()
                    .map(|reply| Response {
                        blocks: vec![Block::Text(reply.into())],
                        stop: StopReason::EndTurn,
                        cached_input_tokens: None,
                    })
                    .collect(),
            ),
            requests: requests.clone(),
        }),
        "classifier-fixture".into(),
        hooks.session.background.clone(),
        crate::settings::Settings::default().auto_mode_policy(None),
    ));
    hooks
}

pub(crate) fn configured_tool_hooks(cwd: &Path, settings: Value) -> ToolHooks {
    let mut directories = DirectorySettings::default();
    directories.configure_hooks(settings.as_object().unwrap(), true, cwd);
    let mut rules = PermissionRules::default();
    rules
        .add_settings(cwd, cwd, false, settings.as_object().unwrap())
        .unwrap();
    let rules = Arc::new(rules);
    Hooks::default()
        .tool_interceptor(false, &directories, || ToolSession {
            host: None,
            session_id: "session".into(),
            transcript_path: cwd.join("transcript.jsonl"),
            cwd: cwd.to_owned(),
            permissions: permission_controls::Controls::new(
                rules.clone(),
                PermissionMode::WorkspaceWrite,
                "default",
                false,
                (false, false),
                Arc::default(),
                Vec::new(),
            ),
            rules,
            permission_host: false,
            mcp_permission_prompt: None,
            deny_unanswered_permissions: false,
            approve: |_| false,
            print: false,
            approval_terminal: false,
            mcp: mcp::Connections::default(),
            agent_type: None,
            background: background_tasks::Tasks::default(),
            stop_hook_cap: 8,
            auto_classifier: None,
            auto_fallback: Arc::default(),
            auto_compaction: false,
            compaction_disabled: false,
        })
        .unwrap()
}
