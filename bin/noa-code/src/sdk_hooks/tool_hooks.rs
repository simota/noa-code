use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::{Interrupt, ToolInvocation, ToolResultContext};
use noa_code_tools::{Approval, ClaudePermissionMode};
use serde_json::{Value, json};

use super::callback::{Answer, Callback, invoke_callbacks};
use super::registration::Hooks;
use super::tool_input::sdk_tool_input;
use crate::auto_permission::{Classifier, Fallback};
use crate::mcp::sdk::Host;
use crate::print_output::canonical_tool;
use crate::settings::DirectorySettings;
use crate::tui::approval_choices;
use crate::{background_tasks, mcp, permission_controls};

#[derive(Clone)]
pub(crate) struct ToolSession {
    pub host: Option<Host>,
    pub session_id: String,
    pub transcript_path: PathBuf,
    pub cwd: PathBuf,
    pub permissions: permission_controls::Controls,
    pub rules: Arc<noa_code_tools::PermissionRules>,
    pub permission_host: bool,
    pub mcp_permission_prompt: Option<String>,
    pub deny_unanswered_permissions: bool,
    pub approve: Approval,
    pub print: bool,
    pub approval_terminal: bool,
    pub mcp: mcp::Connections,
    pub agent_type: Option<String>,
    pub background: background_tasks::Tasks,
    pub stop_hook_cap: usize,
    pub auto_classifier: Option<Classifier>,
    pub auto_fallback: Arc<tokio::sync::Mutex<Fallback>>,
    pub auto_compaction: bool,
    pub compaction_disabled: bool,
}

#[derive(Clone)]
pub(crate) struct ToolHooks {
    pub(super) hooks: Hooks,
    pub(super) session: ToolSession,
    pub(super) directories: DirectorySettings,
    pub(super) agent_id: Option<String>,
    pub(super) parent_transcript: Option<PathBuf>,
    pub(super) profile_mcp: Vec<mcp::Connections>,
    subagent_output: Option<crate::print_output::SubagentOutput>,
    pub(super) plan: bool,
    pub(super) question_timeout: Option<Duration>,
    pub(super) question_vim: crate::settings::VimPreferences,
    pub(super) ide: Option<crate::ide::Session>,
    pub(super) ide_diffs: bool,
    pub(super) telemetry: crate::telemetry::Telemetry,
    pub(super) tool_prep_state:
        Arc<std::sync::Mutex<std::collections::HashMap<String, (Duration, &'static str)>>>,
}

impl Hooks {
    pub(crate) fn tool_interceptor(
        &self,
        needs_session: bool,
        directories: &DirectorySettings,
        session: impl FnOnce() -> ToolSession,
    ) -> Option<ToolHooks> {
        (needs_session
            || directories.has_tool_hooks()
            || !self.pre_tool.is_empty()
            || !self.permission_request.is_empty()
            || !self.permission_denied.is_empty()
            || !self.post_tool.is_empty()
            || !self.tool_failure.is_empty()
            || !self.post_batch.is_empty()
            || !self.stop.is_empty()
            || !self.stop_failure.is_empty()
            || !self.message_display.is_empty()
            || !self.subagent_start.is_empty()
            || !self.subagent_stop.is_empty()
            || !self.teammate_idle.is_empty()
            || !self.task_created.is_empty()
            || !self.task_completed.is_empty())
        .then(|| ToolHooks {
            hooks: self.clone(),
            session: session(),
            directories: directories.clone(),
            agent_id: None,
            parent_transcript: None,
            profile_mcp: Vec::new(),
            subagent_output: None,
            plan: false,
            question_timeout: None,
            question_vim: crate::settings::VimPreferences::default(),
            ide: None,
            ide_diffs: false,
            telemetry: crate::telemetry::Telemetry::disabled(),
            tool_prep_state: Arc::default(),
        })
    }
}

impl ToolHooks {
    pub(super) fn terminal_approval_options(
        &self,
        tool: &str,
        interrupt: Option<&Interrupt>,
    ) -> (bool, bool) {
        let terminal = self.session.approval_terminal && !self.session.print;
        (
            terminal && approval_choices::supports_comments(tool),
            terminal && self.agent_id.is_none() && interrupt.is_some(),
        )
    }

    pub(crate) fn set_ide(&mut self, ide: Option<crate::ide::Session>, ide_diffs: bool) {
        self.ide = ide;
        self.ide_diffs = ide_diffs;
    }

    pub(crate) fn subagent_output(&self) -> Option<crate::print_output::SubagentOutput> {
        self.subagent_output.clone()
    }

    pub(crate) fn set_subagent_output(
        &mut self,
        output: Option<crate::print_output::SubagentOutput>,
    ) {
        self.subagent_output = output;
    }

    pub(crate) fn set_telemetry(&mut self, telemetry: crate::telemetry::Telemetry) {
        self.telemetry = telemetry;
    }

    pub(crate) fn set_permission_tool_inventory(&mut self, connections: &[mcp::Connections]) {
        if self.session.mcp_permission_prompt.is_some() {
            self.profile_mcp = connections.to_vec();
        }
    }

    pub(crate) fn set_question_preferences(
        &mut self,
        timeout: Option<Duration>,
        vim: crate::settings::VimPreferences,
    ) {
        self.question_timeout = timeout;
        self.question_vim = vim;
    }

    pub(crate) fn note_model_request(
        &self,
        request: &noa_code_core::Request<'_>,
        summary_indices: &[usize],
        can_compact: bool,
        tool_result_contexts: &[ToolResultContext<'_>],
    ) {
        if let Some(classifier) = &self.session.auto_classifier {
            classifier.note_request(
                request,
                summary_indices,
                can_compact && self.session.auto_compaction,
                tool_result_contexts,
            );
        }
    }

    pub(super) async fn invoke_sdk_callbacks<'a>(
        &self,
        callbacks: impl Iterator<Item = &'a Callback>,
        input: &Value,
        tool_use_id: Option<&str>,
        interrupt: Option<&Interrupt>,
    ) -> io::Result<Option<Vec<(&'a Callback, Answer)>>> {
        if let Some(host) = &self.session.host {
            invoke_callbacks(callbacks, host, input, tool_use_id, interrupt).await
        } else {
            Ok(Some(Vec::new()))
        }
    }

    pub(crate) fn emit_notice(&self, mut notice: Value) {
        if let Some(host) = &self.session.host {
            if crate::print_output::identify_event(&self.session.session_id, &mut notice).is_ok() {
                host.event(notice);
            }
        } else if let Some(content) = notice["content"].as_str() {
            eprintln!("{}", crate::tui::safe_text(content));
        }
    }

    pub(crate) fn skill_hook_registrar(&self) -> Arc<noa_code_tools::SkillHookRegistrar> {
        let directories = self.directories.clone();
        let project = noa_code_tools::project_root(&self.session.cwd).to_owned();
        let watch_cwd = self.agent_id.is_none().then(|| self.session.cwd.clone());
        Arc::new(move |hooks| {
            directories.register_skill_hooks(hooks, &project, watch_cwd.as_deref())
        })
    }

    pub(super) fn base_input(&self, event_name: &str) -> Value {
        let session = &self.session;
        let permission_mode = if self.plan {
            ClaudePermissionMode::Plan
        } else {
            session
                .permissions
                .active_mode()
                .unwrap_or(ClaudePermissionMode::Manual)
        };
        let mut input = json!({
            "hook_event_name":event_name,
            "session_id":session.session_id,
            "transcript_path":session.transcript_path.to_string_lossy(),
            "cwd":session.cwd.to_string_lossy(),
            "permission_mode":permission_mode.name(),
        });
        if let Some(id) = &self.agent_id {
            input["agent_id"] = json!(id);
        }
        if let Some(kind) = &session.agent_type {
            input["agent_type"] = json!(kind);
        }
        input
    }

    pub(super) fn tool_input(&self, event_name: &str, call: &ToolInvocation<'_>) -> Value {
        let name = canonical_tool(&call.spec.name);
        let mut input = self.base_input(event_name);
        input["tool_name"] = json!(name);
        input["tool_use_id"] = json!(call.id);
        input["tool_input"] = sdk_tool_input(name, call.input, &self.session.cwd);
        if let Some(provenance) = self.session.mcp.tool_provenance(&call.spec.name) {
            input["mcp_server"] = provenance;
        }
        input
    }
}
