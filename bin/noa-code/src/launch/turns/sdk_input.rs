use std::io::{self};
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::{SessionConfig, system_prompt};
use noa_code_core::StopReason;
use noa_code_tools::Approval;

use super::super::options::LaunchCli;
use super::Flow;
use crate::agent_profiles::Followups;
use crate::agent_profiles::MainAgentTools;
use crate::background_tasks::Tasks;
use crate::mcp::Connections;
use crate::plugin_reload::PluginReload;
use crate::print_notices::{
    local_print_notice, reload_skills_notice, session_recap, write_color_notice,
    write_config_notice, write_local_notice, write_mcp_notice, write_model_notice,
    write_recap_notice, write_usage_notice,
};
use crate::print_wait::PrintWait;
use crate::providers::Api;
use crate::providers::Backend;
use crate::review::comparison::Workspace;
use crate::run_exit::{fail, finish_report};
use crate::runtime::{Runtime, Terminal, TurnInterrupt};
use crate::sdk_hooks::EndReason;
use crate::sdk_hooks::StartSource;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::startup_input::sdk_transcript_path;
use crate::{
    background_sessions, background_tasks, config_controls, context_view, doctor, ide,
    import_config, managed_sessions, mcp, model_controls, output_styles, print_input, print_output,
    providers, recap, sdk_hooks, settings, side_questions, tui, usage_view, workflows,
};

mod input_event;
mod selection;
mod session_start;

pub(super) struct SdkInputContext<'a, 'b, 'c, F> {
    pub(super) api: &'a Api,
    pub(super) approve: Approval,
    pub(super) attached_side: &'a Option<side_questions::attached::Worker>,
    pub(super) automatic_storage: bool,
    pub(super) background: &'a Tasks,
    pub(super) cli: &'a LaunchCli,
    pub(super) config_controls: &'a mut config_controls::Controls<'b>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) cwd: &'a PathBuf,
    pub(super) diff_workspace: &'a Option<Arc<Workspace>>,
    pub(super) directories: &'a DirectorySettings,
    pub(super) first_session_id: &'a mut Option<String>,
    pub(super) ide_session: &'a Option<ide::Session>,
    pub(super) input_event: &'a mut Option<(Option<String>, serde_json::Value)>,
    pub(super) installing_carried_agents: bool,
    pub(super) mcp_connections: &'a Connections,
    pub(super) model_controls: &'a mut model_controls::Controls<'b>,
    pub(super) pending_clear: &'a mut Option<(&'c str, Option<String>)>,
    pub(super) pending_handoff: &'a mut Option<String>,
    pub(super) pending_session_start: &'a mut Option<StartSource>,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) plugins: &'a Arc<[noa_code_tools::LocalPlugin]>,
    pub(super) prepare_turn_init: &'a F,
    pub(super) pricing: &'a usage_view::Pricing,
    pub(super) print_wait: &'a PrintWait,
    pub(super) provider: Backend,
    pub(super) record_wakeups: bool,
    pub(super) resume_hook_start: &'a mut Option<tokio::sync::oneshot::Sender<()>>,
    pub(super) resuming_interrupted_turn: bool,
    pub(super) resuming_paused_turn: bool,
    pub(super) runtime: &'a mut Runtime,
    pub(super) save_next: &'a mut bool,
    pub(super) sdk_agent_tools: &'a mut MainAgentTools,
    pub(super) sdk_turn_init: bool,
    pub(super) session_config: &'a mut SessionConfig,
    pub(super) settings: &'a settings::Settings,
    pub(super) skip_deferred_on_resume: bool,
    pub(super) slash_commands: bool,
    pub(super) state: &'a mut ConversationState,
    pub(super) status: &'a mut ExitCode,
    pub(super) store: &'a Option<managed_sessions::Store>,
    pub(super) stream: &'a mut Option<print_input::Stream>,
    pub(super) styles: &'a output_styles::Styles<'a>,
    pub(super) subagent_followups: &'a Followups,
    pub(super) task: &'a mut Option<tui::Task>,
    pub(super) terminal: &'a mut Terminal,
}

pub(super) async fn handle_sdk_input<F>(context: SdkInputContext<'_, '_, '_, F>) -> Flow
where
    F: Fn(&mut Terminal, &Runtime, &SessionConfig, &model_controls::Controls<'_>, &providers::Api),
{
    let SdkInputContext {
        api,
        approve,
        attached_side,
        automatic_storage,
        background,
        cli,
        config_controls,
        context_files,
        cwd,
        diff_workspace,
        directories,
        first_session_id,
        ide_session,
        input_event,
        installing_carried_agents,
        mcp_connections,
        model_controls,
        pending_clear,
        pending_handoff,
        pending_session_start,
        plugin_reload,
        plugins,
        prepare_turn_init,
        pricing,
        print_wait,
        provider,
        record_wakeups,
        resume_hook_start,
        resuming_interrupted_turn,
        resuming_paused_turn,
        runtime,
        save_next,
        sdk_agent_tools,
        sdk_turn_init,
        session_config,
        settings,
        skip_deferred_on_resume,
        slash_commands,
        state,
        status,
        store,
        stream,
        styles,
        subagent_followups,
        task,
        terminal,
    } = context;
    let Some(stream) = stream.as_mut() else {
        return Flow::Proceed(());
    };
    stream.bind_recall_recorder(&state.journal);
    stream.bind_usage_report(
        cli.background_id.as_deref().filter(|_| slash_commands),
        (&session_config.provider, Some(api)),
        Some(&state.journal),
        pricing,
        settings.prompt_cache_ttl(),
    );
    if let ControlFlow::Break(flow) =
        session_start::run_session_start_hooks(session_start::SessionStartHookContext {
            api,
            cli,
            context_files,
            cwd,
            directories,
            input_event,
            mcp_connections,
            model_controls,
            pending_clear,
            pending_session_start,
            plugin_reload,
            prepare_turn_init,
            provider,
            resume_hook_start,
            runtime,
            session_config,
            settings,
            slash_commands,
            state,
            stream,
            task,
            terminal,
        })
        .await
    {
        return flow;
    }
    if let Some(ready) = resume_hook_start.take() {
        let _ = ready.send(());
    }
    if installing_carried_agents {
        return Flow::Proceed(());
    }
    if resuming_interrupted_turn || resuming_paused_turn {
        if let Some((uuid, content)) = input_event.take() {
            stream.queue_read_input(task.take().expect("stream turn task"), uuid, content);
        }
        if let Err(error) = runtime
            .permissions
            .record(session_config, &mut state.journal)
        {
            return Flow::Exit(fail(&format!("cannot save the permission mode: {error}")));
        }
        if sdk_turn_init {
            prepare_turn_init(terminal, runtime, session_config, model_controls, api);
        }
        terminal
            .structured_output
            .as_mut()
            .expect("stream output")
            .begin_background_turn();
        if let Err(error) = background_sessions::activity(cli.background_input.as_deref(), "busy") {
            return Flow::Exit(fail(&format!(
                "cannot record background session state: {error}"
            )));
        }
        return Flow::Proceed(());
    }
    if let ControlFlow::Break(flow) =
        input_event::await_input_event(input_event::InputEventContext {
            api,
            approve,
            attached_side,
            background,
            cli,
            context_files,
            directories,
            input_event,
            mcp_connections,
            model_controls,
            plugin_reload,
            prepare_turn_init,
            print_wait,
            provider,
            record_wakeups,
            runtime,
            sdk_agent_tools,
            sdk_turn_init,
            session_config,
            settings,
            slash_commands,
            state,
            status,
            stream,
            task,
            terminal,
        })
        .await
    {
        return flow;
    }
    if let Err(error) = runtime
        .permissions
        .record(session_config, &mut state.journal)
    {
        return Flow::Exit(fail(&format!("cannot save the permission mode: {error}")));
    }
    let (uuid, content) = input_event.take().expect("stream turn input");
    let stream_task = task.as_mut().expect("stream turn task");
    if slash_commands
        && stream_task.bound_command.is_none()
        && !stream_task.has_attachments()
        && !settings.workflows_disabled()
        && let Some(prompt) = workflows::command_launch_prompt(
            &stream_task.text,
            |name| context_files.user_skill(name),
            |name| {
                workflows::catalog::find_workflow(
                    name,
                    &session_config.cwd,
                    plugin_reload.config,
                    plugins,
                    settings.trusts_project_workflows(),
                )
                .is_some()
            },
        )
    {
        stream_task.text = prompt;
    }
    if stream_task.bound_command == Some(print_input::BoundCommand::Skill)
        && !directories.has_prompt_hooks()
        && !stream.hooks().has_prompt()
        && let Err(error) = stream_task.apply_project_skill(context_files)
    {
        terminal
            .structured_output
            .as_mut()
            .expect("stream output")
            .event(serde_json::json!({
                "type":"system", "subtype":background_sessions::COMMAND_BINDING_NOTICE,
                "message": format!("Cannot load skill: {}", tui::safe_text(&error.to_string())),
            }));
        *task = None;
        return Flow::NextTurn;
    }
    let stream_task = task.as_ref().expect("stream turn task");
    let text = if !slash_commands || stream_task.has_attachments() {
        ""
    } else {
        &stream_task.text
    };
    let clear = tui::clear_invocation(text);
    let clear_uuid = clear.and(uuid.as_deref()).map(str::to_owned);
    if sdk_turn_init && clear.is_none() {
        prepare_turn_init(terminal, runtime, session_config, model_controls, api);
    }
    let output = terminal.structured_output.as_mut().expect("stream output");
    output.emit_session_state(print_output::SessionState::Running);
    let resume_deferred = !skip_deferred_on_resume
        && state
            .history
            .1
            .as_ref()
            .is_some_and(noa_code_agent::is_deferred)
        && task
            .as_ref()
            .is_some_and(|task| task.text.is_empty() && !task.has_attachments());
    let replay = if !stream.replay() || resume_deferred {
        None
    } else if let Some((_, argument)) = clear {
        clear_uuid.as_ref().map(|_| serde_json::json!(format!(
                "<command-name>/clear</command-name>\n            <command-message>clear</command-message>\n            <command-args>{argument}</command-args>"
            )))
    } else {
        Some(content)
    };
    let replay = output.begin_input_turn(uuid, replay);
    if let Err(error) = replay.and_then(|()| {
        if clear.is_none()
            && !directories.has_prompt_hooks()
            && !stream.hooks().has_prompt()
            && (!sdk_turn_init
                || (model_controls::Command::parse(text).is_none()
                    && config_controls::command(text).is_none()
                    && output_styles::command(text).is_none()))
        {
            output.replay_input()
        } else {
            Ok(())
        }
    }) {
        return Flow::Exit(fail(&format!(
            "cannot write the user acknowledgment: {error}"
        )));
    }
    if stream_task.text.is_empty() && !stream_task.has_attachments() && !resume_deferred {
        if let Err(error) = write_local_notice(Some(output), "") {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        return Flow::NextTurn;
    }
    if let Some(report) = reload_skills_notice(text, context_files).or_else(|| styles.notice(text))
    {
        output.set_output_style(styles.apply_live_settings());
        if let Err(error) = write_local_notice(Some(output), &report) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        *status = finish_report(&StopReason::EndTurn, &report, &mut terminal.reporter);
        return Flow::NextTurn;
    }
    if let Some(report) = plugin_reload
        .notice(text, !state.history.0.is_empty())
        .await
    {
        if let Err(error) = write_local_notice(Some(output), &report) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        *status = finish_report(&StopReason::EndTurn, &report, &mut terminal.reporter);
        return Flow::NextTurn;
    }
    if recap::command(text) {
        let report = session_recap(&runtime.agent, state).await;
        if let Err(error) = write_recap_notice(Some(output), &report) {
            return Flow::Exit(fail(&format!("cannot write the recap: {error}")));
        }
        return Flow::NextTurn;
    }
    if let Some((command, name)) = clear {
        if let Some(uuid) = &clear_uuid {
            output.command_lifecycle(uuid, "queued");
            output.command_lifecycle(uuid, "started");
        }
        let reason = EndReason::Clear;
        let session = output.session_id();
        let hook_input = stream.hooks().has_session_end(reason).then(|| {
            serde_json::json!({
                "session_id": session,
                "transcript_path": sdk_transcript_path(session, state.journal.path()),
                "cwd": cwd,
            })
        });
        let prompt = match directories
            .prepare_conversation_prompt(&context_files.explicit_workspace_directories())
        {
            Ok(prompt) => prompt,
            Err(error) => {
                if let Err(error) = write_local_notice(
                    Some(output),
                    &format!("Cannot start a new conversation: {error}"),
                ) {
                    return Flow::Exit(fail(&format!("cannot write the result: {error}")));
                }
                return Flow::NextTurn;
            }
        };
        match state.clear(session_config, name, false, None, prompt.is_some()) {
            Ok(Some(path)) => directories.set_transcript(path),
            Ok(None) => {}
            Err(error) => {
                return Flow::Exit(fail(&format!("cannot start a new conversation: {error}")));
            }
        }
        if let Err(error) = runtime.permissions.reset_plan(None) {
            return Flow::Exit(fail(&format!("cannot reset the session plan: {error}")));
        }
        if let Some(limits) = &api.rate_limits {
            limits.reset();
        }
        if let Some(side) = &attached_side {
            side.reset();
        }
        background.reset_conversation().await;
        mcp_connections.held_skills.clear();
        if hook_input.is_some() || directories.has_end_hooks() {
            let hooks = stream.hooks().clone();
            let host = stream.mcp_host();
            let budget = directories.session_end_budget(reason);
            let interrupt = TurnInterrupt::protocol();
            let token = interrupt.token();
            stream
                .while_running(
                    async {
                        tokio::join!(directories.end_session(cwd, reason), async {
                            if let Some(input) = hook_input {
                                hooks.session_end(host, input, reason, budget, token).await;
                            }
                        });
                    },
                    token,
                    &mut io::stdout(),
                    Some((plugin_reload, false)),
                    false,
                    async |_| print_input::SessionResponse::Ack(Err("Session is clearing".into())),
                )
                .await;
        }
        if stream.ending() {
            return Flow::Exit(ExitCode::SUCCESS);
        }
        if let Err(error) = output.begin_clear_conversation() {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        *pending_session_start = Some(sdk_hooks::StartSource::Clear);
        *pending_clear = Some((command, clear_uuid));
        stream.set_session_id(output.session_id());
        *first_session_id = Some(output.session_id().to_owned());
        *save_next = automatic_storage;
        if let Err(error) =
            directories.start_session(None, first_session_id.as_deref(), *save_next, true)
        {
            return Flow::Exit(fail(&format!("cannot prepare directory hooks: {error}")));
        }
        *pending_handoff = None;
        subagent_followups.clear();
        if let Some(workspace) = diff_workspace.clone() {
            let rules = runtime.permissions.rules().clone();
            tokio::task::spawn_blocking(move || workspace.reset(Some(&rules)))
                .await
                .ok();
        }
        terminal.clear_web_search_limit();
        terminal.reset_conversation();
        if let Some(prompt) = prompt {
            session_config.system = system_prompt(cwd);
            directories.promote_main_agent_prefix();
            directories.apply_conversation_prompt(prompt, false);
        }
        *status = finish_report(&StopReason::EndTurn, "", &mut terminal.reporter);
        return Flow::NextTurn;
    }
    if let Some(argument) = config_controls::command(text) {
        let current_model = session_config.model.clone();
        let auto_compact = config_controls.auto_compaction_enabled();
        let before_thinking = model_controls.thinking();
        let report = config_controls
            .apply_settings(argument, async |name| {
                model_controls
                    .apply_configuration(
                        (provider, api),
                        runtime,
                        session_config,
                        &mut state.journal,
                        name,
                        model_controls::Environment::Print,
                    )
                    .await
                    .unwrap_or_else(|error| tui::safe_text(&error.to_string()))
            })
            .await;
        if current_model != session_config.model {
            output.set_model(&settings.request_model(provider, &session_config.model, false));
        }
        if auto_compact != config_controls.auto_compaction_enabled()
            || provider == Backend::Anthropic && before_thinking != model_controls.thinking()
        {
            model_controls.use_session_model((provider, api), runtime, session_config);
        }
        output.set_output_style(styles.apply_live_settings());
        if let Err(error) = write_config_notice(Some(output), &report, settings) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        *status = finish_report(&StopReason::EndTurn, &report, &mut terminal.reporter);
        return Flow::NextTurn;
    }
    if let Some(notice) = local_print_notice(text, settings.compaction_disabled()) {
        if let Err(error) = notice.write(Some(output)) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        *status = finish_report(
            &StopReason::EndTurn,
            notice.report(),
            &mut terminal.reporter,
        );
        return Flow::NextTurn;
    }
    if let Some(command) = usage_view::command(text) {
        let usage_api = (provider == Backend::Anthropic).then_some(api);
        let account = usage_view::AccountUsage::load(command, usage_api).await;
        if let Err(error) = write_usage_notice(
            Some(output),
            pricing,
            &session_config.provider,
            (
                &state.journal.recorded_usage(),
                Some(&state.journal.context().prompt_cache),
            ),
            command,
            settings.prompt_cache_ttl(),
            account,
        ) {
            return Flow::Exit(fail(&format!("cannot write the usage report: {error}")));
        }
        return Flow::NextTurn;
    }
    if let Some(argument) = tui::color_command(text) {
        let report = match tui::apply_color(&mut state.journal, argument) {
            Ok(report) => report,
            Err(error) => {
                return Flow::Exit(fail(&format!("cannot save session color: {error}")));
            }
        };
        if *save_next && !state.journal.is_saved() && state.journal.context().color.is_some() {
            let store = store.as_ref().expect("automatic session store");
            if let Err(error) =
                state.save_managed(store, session_config, first_session_id.as_deref(), true)
            {
                return Flow::Exit(fail(&format!("cannot save the session: {error}")));
            }
            first_session_id.take();
            *save_next = false;
        }
        if let Err(error) = write_color_notice(Some(output), &report) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        return Flow::NextTurn;
    }
    if !stream_task.has_attachments()
        && let Some(command) = mcp::SlashCommand::parse(text)
    {
        if let Err(error) = write_mcp_notice(Some(output), &command.report(mcp_connections)) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        return Flow::NextTurn;
    }
    if slash_commands && !stream_task.has_attachments() && ide::command(text) {
        let report = ide::show(ide_session.as_ref(), cwd, false, false).await;
        if let Err(error) = write_local_notice(Some(output), &report) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        return Flow::NextTurn;
    }
    if slash_commands
        && !stream_task.has_attachments()
        && let Some(args) = import_config::command(text)
    {
        let report = import_config::execute(args, cwd, None)
            .await
            .unwrap_or_else(|error| error);
        if let Err(error) = write_local_notice(Some(output), &report) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        return Flow::NextTurn;
    }
    if plugin_reload.local_doctor(text) {
        if let Err(error) = plugin_reload.write_doctor_report(
            Some(output),
            text,
            &state.history.0,
            mcp_connections,
            doctor::UsageSource::Journal(&state.journal),
        ) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        return Flow::NextTurn;
    }
    if let Some(command) = background_tasks::Command::parse(text) {
        let report = background.command(command);
        if let Err(error) = write_local_notice(Some(output), &report) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        return Flow::NextTurn;
    }
    if let Some(command) = workflows::runtime::Command::parse(text) {
        let report = runtime.workflows.render_command(
            command,
            &session_config.cwd,
            (
                plugin_reload.config,
                plugins,
                settings.trusts_project_workflows(),
            ),
            settings.workflows_disabled(),
        );
        if let Err(error) = write_local_notice(Some(output), &report) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        return Flow::NextTurn;
    }
    if tui::split_command(text).0 == "/workflow-authoring" {
        let report = if settings.workflows_disabled() {
            "Dynamic workflows are disabled."
        } else {
            workflows::catalog::WORKFLOW_AUTHORING_SKILL_BODY
        };
        if let Err(error) = write_local_notice(Some(output), report) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        return Flow::NextTurn;
    }
    if let Some(all) = tui::context_command(text) {
        if let Err(error) =
            context_view::View::current(session_config, state, &runtime.agent.system_prompt())
                .show(all, Some(output))
        {
            return Flow::Exit(fail(&format!("cannot write the context report: {error}")));
        }
        *status = ExitCode::SUCCESS;
        return Flow::NextTurn;
    }
    if let Some(command) = model_controls::Command::parse(text) {
        let environment = if cli.background_input.is_some() && command.attached() {
            model_controls::Environment::Plain
        } else {
            model_controls::Environment::Print
        };
        let work = model_controls.apply_command(
            (provider, api),
            runtime,
            session_config,
            &mut state.journal,
            command,
            environment,
        );
        let report = match stream.pump_model_hooks(&mut io::stdout(), work).await {
            Ok(Ok(report)) => report,
            Ok(Err(error)) | Err(error) => return Flow::Exit(fail(&error.to_string())),
        };
        output.set_model(&settings.request_model(provider, &session_config.model, false));
        if let Err(error) = write_model_notice(Some(output), command, &report) {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        return Flow::NextTurn;
    }
    if resume_deferred {
        *task = None;
    }
    Flow::Proceed(())
}
