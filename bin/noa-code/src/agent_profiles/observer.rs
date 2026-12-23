use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noa_code_agent::{
    HookFeedback, HookResponse, Interrupt, Observer, RecordedUsage, StopCheck, StopFailure,
};
use noa_code_core::{
    Block, Message, ModelError, Request, Role, StopReason, TokenUsage, ToolOutput,
    ToolSearchCatalog, ToolSpec,
};
use noa_code_tools::memory::MemoryDirectory;
use noa_code_tools::{ContextFiles, ReadState, SkillShellRuntime};
use serde_json::{Map, Value};

use crate::print_output::SubagentTranscript;
use crate::{
    background_tasks, mcp, model_worker, runtime, sdk_file, sdk_hooks, shell_mode, shutdown, tui,
};

use super::SESSION_USAGE;
use super::child_skill::ChildSkillModel;
use super::delegator::Delegator;
use super::skill_runner::WorkflowLink;
use super::stall;
use super::store::Store;

pub(super) struct QuietAgent {
    pub(super) interrupt: Option<Interrupt>,
    pub(super) job: Option<background_tasks::Job>,
    pub(super) plan: bool,
    pub(super) hooks: Option<sdk_hooks::ToolHooks>,
    pub(super) profile_hooks: Map<String, Value>,
    pub(super) memory: Option<MemoryDirectory>,
    pub(super) tasks: background_tasks::Tasks,
    pub(super) shutdown: Option<shutdown::Recording>,
    pub(super) read_state: ReadState,
    pub(super) conversation_worker: Option<model_worker::Client>,
    pub(super) skill_model: Option<ChildSkillModel>,
    pub(super) skill_shell: SkillShellRuntime,
    pub(super) turn_driver: Option<model_worker::RemoteTurn>,
    pub(super) handoff: Option<(Arc<background_tasks::agent_handoff::Control>, Store)>,
    pub(super) arrival: Option<background_tasks::agent_handoff::Arrival>,
    pub(super) carried_shells: Vec<shell_mode::process::Received>,
    pub(super) usage_agent: Option<String>,
    pub(super) loaded_usage_skills: Vec<String>,
    usage_skills: Option<ContextFiles>,
    pub(super) usage_mcp: Vec<mcp::Connections>,
    pub(super) subagent_transcript: Option<Box<SubagentTranscript>>,
    pub(super) exported_usage: Option<Arc<Mutex<TokenUsage>>>,
    advisor_call: Option<String>,
    pub(super) stall: stall::StallWatch,
    pub(super) workflow: Option<WorkflowLink>,
}

impl QuietAgent {
    pub(super) fn new(
        interrupt: Option<Interrupt>,
        job: Option<background_tasks::Job>,
        plan: bool,
        tasks: background_tasks::Tasks,
        shutdown: Option<shutdown::Recording>,
    ) -> Self {
        Self {
            interrupt,
            job,
            plan,
            hooks: None,
            profile_hooks: Default::default(),
            memory: None,
            tasks,
            shutdown,
            read_state: ReadState::default(),
            conversation_worker: None,
            skill_model: None,
            skill_shell: SkillShellRuntime::default(),
            turn_driver: None,
            handoff: None,
            arrival: None,
            carried_shells: Vec::new(),
            usage_agent: None,
            loaded_usage_skills: Vec::new(),
            usage_skills: None,
            usage_mcp: Vec::new(),
            subagent_transcript: None,
            exported_usage: None,
            advisor_call: None,
            stall: stall::StallWatch::new(runtime::subagent_stall_timeout()),
            workflow: None,
        }
    }

    pub(super) fn with_profile_hooks(mut self, hooks: Map<String, Value>) -> Self {
        self.profile_hooks = hooks;
        self
    }

    fn record_message(&self, message: &Message) {
        if let Some(job) = &self.job
            && let Some(transcript) = job.transcript()
        {
            transcript.message(message);
            if message.role == noa_code_core::Role::Assistant {
                for block in &message.blocks {
                    if let Block::Text(text) = block
                        && !text.trim().is_empty()
                    {
                        job.write_pane_response(text);
                    }
                }
            }
        }
    }

    fn clear_advisor_activity(&mut self) {
        self.advisor_call = None;
        if let Some(transcript) = self
            .job
            .as_ref()
            .and_then(background_tasks::Job::transcript)
        {
            transcript.advisor_activity(None);
        }
    }

    pub(super) fn with_usage_context(
        mut self,
        delegator: &Delegator,
        profile: Option<&mcp::ProfileConnections>,
    ) -> Self {
        self.usage_skills = Some(delegator.context_files.clone());
        self.usage_mcp = profile
            .map(mcp::ProfileConnections::connections)
            .into_iter()
            .chain(delegator.mcp.as_ref())
            .cloned()
            .collect();
        self
    }

    pub(super) fn with_read_state(mut self, state: ReadState) -> Self {
        self.read_state = state;
        self
    }

    pub(super) fn with_memory(mut self, directory: Option<MemoryDirectory>) -> Self {
        self.memory = directory;
        self
    }

    pub(super) fn with_skill_model(mut self, model: Option<ChildSkillModel>) -> Self {
        self.skill_model = model;
        self
    }

    pub(super) fn with_skill_shell(mut self, shell: SkillShellRuntime) -> Self {
        self.skill_shell = shell;
        self
    }
}

impl Observer for QuietAgent {
    fn budget_exhausted(&self) -> bool {
        self.tasks.spend().exhausted()
    }
    fn running_background_task_context(&self) -> Option<String> {
        self.tasks.running_task_context()
    }
    fn pause_at_model_request(&self) -> Option<Interrupt> {
        self.handoff
            .as_ref()
            .and_then(|(control, _)| control.pause_token())
    }
    fn on_model_request(&mut self) {
        self.stall.waiting_on_model();
    }
    fn on_model_attempt(&mut self, _: Duration) {
        self.stall.progressed();
    }
    fn on_text(&mut self, text: &str) {
        self.stall.progressed();
        if let Some(link) = &self.workflow {
            link.responded();
        }
        if let Some(transcript) = self
            .job
            .as_ref()
            .and_then(background_tasks::Job::transcript)
        {
            transcript.text(text);
        }
    }
    fn on_server_tool(&mut self, model: Option<&str>, block: &Value) {
        self.stall.progressed();
        if let Some(job) = &self.job
            && let Some(status) =
                tui::transcript::advisor_status(&mut self.advisor_call, model, block)
        {
            if let Some(transcript) = job.transcript() {
                transcript.advisor_activity(Some(&status));
            }
            job.write_pane_response(&status);
        }
    }
    fn on_user_input(&mut self, message: &Message) {
        if let Some(transcript) = &mut self.subagent_transcript {
            transcript.message(message, None, true);
        }
        self.record_message(message);
    }
    fn on_message(&mut self, message: &Message, stop: Option<&StopReason>) {
        if message.role == Role::Assistant {
            self.stall.answered();
        }
        if message.role == Role::Assistant
            && (self.advisor_call.is_none() || stop != Some(&StopReason::Continue))
        {
            self.clear_advisor_activity();
        }
        if let Some(transcript) = &mut self.subagent_transcript {
            transcript.message(message, stop, false);
        }
        self.record_message(message);
    }
    fn on_tool_call(&mut self, name: &str, input: &Value) {
        if let Some(link) = &self.workflow {
            link.tool_call(name, input);
        }
        if let Some(job) = &self.job {
            job.write_pane_response(&format!("Tool {name}"));
        }
    }
    fn on_tool_result(&mut self, name: &str, output: &ToolOutput) {
        if let Some(link) = &self.workflow
            && link.tool_result(name, output)
            && let Some(interrupt) = &self.interrupt
        {
            interrupt.request();
        }
        if let Some(job) = &self.job
            && self.tasks.progress_summary_policy().sdk_enabled
        {
            let summary = self
                .tasks
                .progress_summary_policy()
                .should_request_summary()
                .then(|| format!("Completed {name}"));
            self.tasks
                .emit_subagent_progress(job, name, summary.as_deref());
        }
    }
    fn finish_after_tool_batch(&self) -> Option<&'static str> {
        if self
            .workflow
            .as_ref()
            .is_some_and(|link| link.state().answer.is_some())
        {
            return Some(noa_code_tools::StructuredOutput::NAME);
        }
        self.job
            .as_ref()
            .is_some_and(background_tasks::Job::is_shutting_down)
            .then_some("Teammate approved the shutdown request.")
    }
    fn on_final_answer(&mut self, answer: Value) {
        if let Some(link) = &self.workflow {
            link.state().answer = Some(answer);
        }
    }
    fn on_request_context(
        &mut self,
        request: &Request<'_>,
        summary_indices: &[usize],
        can_compact: bool,
        tool_result_contexts: &[noa_code_agent::ToolResultContext<'_>],
    ) {
        if let Some(hooks) = &self.hooks {
            hooks.note_model_request(request, summary_indices, can_compact, tool_result_contexts);
        }
        self.read_state
            .set_read_tool_available(request.tools.iter().any(|tool| tool.name == "read"));
    }
    fn on_primary_model(&mut self, model: &str) {
        if let Some(transcript) = &mut self.subagent_transcript {
            transcript.model = model.to_owned();
        }
        self.read_state
            .set_implicit_reads(sdk_file::allows_implicit_read(model));
    }
    fn on_model_fallback(&mut self, _: &str, model: &str) {
        self.clear_advisor_activity();
        self.on_primary_model(model);
    }
    fn on_retry(&mut self, _: &ModelError, _: Duration, _: u32, _: u32) {
        self.stall.progressed();
        self.clear_advisor_activity();
    }
    fn on_auto_compaction(&mut self, _: Option<u64>) {
        if let Some(files) = &self.usage_skills {
            files.reload_skills();
        }
        if let Some(pairing) = self
            .skill_model
            .as_ref()
            .and_then(|model| model.advisor_pairing.as_ref())
        {
            pairing.reset();
        }
    }
    fn on_usage(&mut self, usage: &TokenUsage) {
        if let Some(link) = &self.workflow {
            link.state().tokens = usage
                .input_tokens
                .unwrap_or(0)
                .saturating_add(usage.output_tokens.unwrap_or(0));
        }
        if let Some(recorded) = &self.exported_usage {
            *recorded.lock().expect("exported Agent usage") = usage.clone();
        }
        if let Some(transcript) = &mut self.subagent_transcript {
            transcript.usage = usage.clone();
        }
    }
    fn before_stop<'a>(
        &'a self,
        check: StopCheck<'a>,
        interrupt: Option<&'a Interrupt>,
    ) -> HookResponse<'a> {
        Box::pin(async move {
            let Some(hooks) = &self.hooks else {
                return HookFeedback::default();
            };
            let mut feedback = hooks.before_stop(check, interrupt).await;
            if feedback.stop_after.is_none()
                && feedback.context.is_empty()
                && !interrupt.is_some_and(Interrupt::requested)
                && let Some(name) = self
                    .job
                    .as_ref()
                    .and_then(background_tasks::Job::idle_candidate)
            {
                hooks
                    .before_teammate_idle(name, &mut feedback, interrupt)
                    .await;
            }
            feedback
        })
    }
    fn on_stop_failure<'a>(
        &'a mut self,
        failure: StopFailure<'a>,
        interrupt: Option<&'a Interrupt>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(sdk_hooks::stop_failure(
            self.hooks.as_ref(),
            failure,
            interrupt,
        ))
    }
    fn tool_interceptor(&self) -> Option<&dyn noa_code_agent::ToolInterceptor> {
        self.hooks
            .as_ref()
            .map(|hooks| hooks as &dyn noa_code_agent::ToolInterceptor)
    }
    fn turn_driver(&mut self) -> Option<&mut dyn noa_code_agent::TurnDriver> {
        self.turn_driver
            .as_mut()
            .map(|driver| driver as &mut dyn noa_code_agent::TurnDriver)
    }
    fn on_tool_notice(&mut self, notice: Value) {
        if let Some(hooks) = &self.hooks {
            hooks.emit_notice(notice);
        }
    }
    fn record_request_usage(&mut self, usage: &RecordedUsage) -> io::Result<()> {
        if let Some(model) = usage.model.as_deref() {
            self.read_state
                .set_read_context_tokens(runtime::file_read_room(
                    crate::settings::Settings::default().model_context_window(model),
                    crate::settings::canonical_id(model).starts_with("claude-"),
                    &usage.tokens,
                ));
        }
        self.tasks.record_usage(usage);
        SESSION_USAGE
            .try_with(|recorder| {
                if let Some(recorder) = recorder {
                    recorder.record(usage.clone())?;
                }
                Ok(())
            })
            .unwrap_or(Ok(()))
    }

    fn project_request_messages<'a>(
        &self,
        messages: Cow<'a, [Message]>,
        tools: &[ToolSpec],
        catalog: Option<ToolSearchCatalog<'_>>,
    ) -> Cow<'a, [Message]> {
        mcp::project_instructions(messages, tools, catalog, &self.usage_mcp, false)
    }

    fn request_extensions(
        &self,
        request: &Request<'_>,
        servers: &BTreeSet<String>,
    ) -> Option<noa_code_agent::RequestExtensions> {
        Some(runtime::usage_extensions(
            request,
            servers,
            self.usage_skills.as_ref(),
            &self.usage_mcp,
            (self.usage_agent.as_deref(), &self.loaded_usage_skills),
        ))
    }
    fn take_background_notifications(&mut self) -> Vec<String> {
        let mut notifications = self.tasks.take_child_shell_notifications();
        if let Some(job) = &self.job {
            notifications.extend(job.take_messages(false));
            if let Some(transcript) = job.transcript() {
                transcript.background(&notifications);
            }
        }
        notifications
    }
    fn take_model_context(&mut self) -> Vec<String> {
        self.tasks.take_monitor_context()
    }
    fn interrupt(&self) -> Option<Interrupt> {
        self.interrupt.clone().or_else(runtime::active_interrupt)
    }
}
