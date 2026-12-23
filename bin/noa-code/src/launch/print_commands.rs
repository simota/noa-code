use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::{SessionConfig, SessionContext, SessionResume};

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::goal_command::{local_goal, write_goal_notice};
use crate::launch_model::{configure_initial_model, finish_model_switch_report, local_model};
use crate::mcp::Connections;
use crate::plugin_reload::PluginReload;
use crate::print_input::Stream;
use crate::print_notices::{
    local_print_notice, reload_skills_notice, write_color_notice, write_config_notice,
    write_local_notice, write_mcp_notice, write_model_notice, write_recap_notice,
    write_usage_notice,
};
use crate::providers::{Backend, SelectedModel};
use crate::run_exit::fail;
use crate::sdk_hooks::StartSource;
use crate::session_start::SessionStart;
use crate::settings::DirectorySettings;
use crate::startup_input::{StartupInputOptions, next_startup_sdk_input};
use crate::tui::Task;
use crate::usage_view::Pricing;
use crate::{
    config_controls, context_view, doctor, goal, ide, import_config, managed_sessions, mcp,
    model_controls, model_switch_hooks, output_styles, permission_controls, print_input,
    print_output, providers, recap, settings, tui, usage_view, worktree,
};

pub(super) struct LocalPrintContext<'a, 'b, 'c, 'd, P, S, T> {
    pub(super) options: &'a LaunchOptions,
    pub(super) automatic_resume: &'a Option<String>,
    pub(super) cli: &'a LaunchCli,
    pub(super) command_model: &'a mut Option<String>,
    pub(super) command_start: bool,
    pub(super) compaction_allowed: bool,
    pub(super) config_controls: &'a mut config_controls::Controls<'d>,
    pub(super) configured_model: Option<SelectedModel>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) custom_worktree: &'a mut Option<worktree::hooks::Launch>,
    pub(super) cwd: &'a PathBuf,
    pub(super) directories: &'a DirectorySettings,
    pub(super) early_start_hook: Option<(StartSource, bool)>,
    pub(super) first_session_id: &'a Option<String>,
    pub(super) ide_session: &'a Option<ide::Session>,
    pub(super) input_event: &'a mut Option<(Option<String>, serde_json::Value)>,
    pub(super) launch_source: StartSource,
    pub(super) mcp_connections: &'a Connections,
    pub(super) model: &'a Option<String>,
    pub(super) model_controls: &'a mut model_controls::Controls<'b>,
    pub(super) name: &'a mut Option<String>,
    pub(super) permission_controls: &'a permission_controls::Controls,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) prepare_sdk_init: &'a P,
    pub(super) pricing: &'a Pricing,
    pub(super) recorded_system: &'a String,
    pub(super) resume_hook_start: &'a mut Option<tokio::sync::oneshot::Sender<()>>,
    pub(super) save_next: &'a mut bool,
    pub(super) saved_config: Option<&'a SessionConfig>,
    pub(super) sdk_turn_init: bool,
    pub(super) session_agent: &'a Option<noa_code_agent::SessionAgent>,
    pub(super) session_path: &'a Option<PathBuf>,
    pub(super) settings: &'a settings::Settings,
    pub(super) start: SessionStart<'c>,
    pub(super) startup_backend: Backend,
    pub(super) startup_deferred: bool,
    pub(super) startup_goal: &'a mut goal::Session,
    pub(super) startup_peer_pending: S,
    pub(super) startup_schedules: bool,
    pub(super) startup_tool_specs: T,
    pub(super) store: &'a Option<managed_sessions::Store>,
    pub(super) stream: &'a mut Option<Stream>,
    pub(super) structured_output: &'a mut Option<print_output::Output>,
    pub(super) styles: &'a output_styles::Styles<'a>,
    pub(super) supplied_initial_message: bool,
    pub(super) system: &'a String,
    pub(super) task: &'a mut Option<Task>,
    pub(super) unrecorded_new_prompt: bool,
    pub(super) wake_for_peers: bool,
}

pub(super) async fn run_local_print_commands<'c, P, S, T, I>(
    context: LocalPrintContext<'_, '_, 'c, '_, P, S, T>,
) -> Result<SessionStart<'c>, ExitCode>
where
    P: Fn(
        &mut print_output::Output,
        (Backend, &str),
        Vec<String>,
        model_controls::FastModeStatus,
        Option<&providers::Api>,
    ),
    S: Fn() -> bool,
    T: Fn() -> I + Copy,
    I: Iterator<Item = noa_code_core::ToolSpec>,
{
    let LocalPrintContext {
        options,
        automatic_resume,
        cli,
        mut command_model,
        command_start,
        compaction_allowed,
        config_controls,
        mut configured_model,
        context_files,
        custom_worktree,
        cwd,
        directories,
        early_start_hook,
        first_session_id,
        ide_session,
        input_event,
        launch_source,
        mcp_connections,
        model,
        model_controls,
        mut name,
        permission_controls,
        permission_rules,
        plugin_reload,
        prepare_sdk_init,
        pricing,
        recorded_system,
        resume_hook_start,
        save_next,
        saved_config,
        sdk_turn_init,
        session_agent,
        session_path,
        settings,
        mut start,
        startup_backend,
        startup_deferred,
        startup_goal,
        startup_peer_pending,
        startup_schedules,
        startup_tool_specs,
        store,
        stream,
        mut structured_output,
        styles,
        supplied_initial_message,
        system,
        task,
        unrecorded_new_prompt,
        wake_for_peers,
    } = context;
    let LaunchOptions {
        auto_route,
        explorer,
        interactive,
        provider,
        slash_commands,
        streamed_input,
        ..
    } = *options;
    while !interactive
        && !explorer
        && automatic_resume.is_none()
        && !(streamed_input
            && (command_start
                || stream
                    .as_ref()
                    .is_some_and(|stream| stream.hooks().needs_session_start(launch_source))))
        && let Some(text) = task
            .as_ref()
            .filter(|task| !task.has_attachments())
            .map(|task| task.text.as_str())
        && (text.is_empty() && !startup_deferred
            || slash_commands
                && (tui::context_command(text).is_some()
                    || usage_view::command(text).is_some()
                    || recap::command(text)
                    || goal::command(text).is_some_and(|command| local_goal(command, settings))
                    || local_print_notice(text, settings.compaction_disabled()).is_some()
                    || tui::reload_skills_command(text).is_some()
                    || !supplied_initial_message && output_styles::command(text).is_some()
                    || !supplied_initial_message && tui::reload_plugins_command(text).is_some()
                    || tui::color_command(text).is_some()
                    || config_controls::command(text).is_some()
                    || plugin_reload.local_doctor(text)
                    || import_config::is_command(text)
                    || mcp::SlashCommand::parse(text).is_some()
                    || ide::command(text)
                    || model_controls::Command::parse(text).is_some()))
    {
        if !sdk_turn_init && let Some(output) = &mut structured_output {
            output.set_connection_info(startup_backend.sdk_connection_info(settings, None));
        }
        if let Some(stream) = stream.as_mut() {
            let output = structured_output.as_mut().expect("stream output");
            let (uuid, content) = input_event.take().expect("stream turn input");
            if sdk_turn_init {
                let selection = match local_model(
                    saved_config,
                    provider,
                    model.as_deref(),
                    command_model.as_deref(),
                    model_controls,
                ) {
                    Ok(selection) => selection,
                    Err(error) => return Err(fail(&error)),
                };
                prepare_sdk_init(
                    output,
                    (selection.backend, &selection.model),
                    startup_tool_specs().map(|spec| spec.name).collect(),
                    model_controls.fast_mode_status(selection.backend),
                    None,
                );
            }
            if let Err(error) = output
                .begin_input_turn(uuid, stream.replay().then_some(content))
                .and_then(|()| {
                    if sdk_turn_init {
                        Ok(())
                    } else {
                        output.replay_input()
                    }
                })
            {
                return Err(fail(&format!(
                    "cannot write the user acknowledgment: {error}"
                )));
            }
        }
        let result = if text.is_empty() {
            write_local_notice(structured_output.as_mut(), "")
        } else if let Some(report) = reload_skills_notice(text, context_files) {
            write_local_notice(structured_output.as_mut(), &report)
        } else if !supplied_initial_message && let Some(report) = styles.notice(text) {
            if let Some(output) = &mut structured_output {
                output.set_output_style(styles.apply_live_settings());
            }
            write_local_notice(structured_output.as_mut(), &report)
        } else if !supplied_initial_message
            && let Some(report) = plugin_reload
                .notice(
                    text,
                    start
                        .continuing_snapshot()
                        .is_some_and(|snapshot| !snapshot.messages.is_empty()),
                )
                .await
        {
            write_local_notice(structured_output.as_mut(), &report)
        } else if let Some(command) = goal::command(text) {
            let report = if !settings.allows_session_goal() {
                goal::UNAVAILABLE.to_owned()
            } else {
                match command {
                    goal::Command::Status => start.continuing_snapshot().map_or_else(
                        || goal::EMPTY.into(),
                        |saved| startup_goal.status(&saved.context),
                    ),
                    goal::Command::Clear => match start.clear_goal() {
                        Ok(report) => {
                            startup_goal.sync_condition(None);
                            if let Some(output) = &mut structured_output {
                                output.goal_started_at(None);
                            }
                            report
                        }
                        Err(error) => return Err(fail(&error)),
                    },
                    goal::Command::Set(condition) => goal::validate(condition)
                        .expect_err("validated local goal command")
                        .to_owned(),
                }
            };
            write_goal_notice(structured_output.as_mut(), &report)
        } else if recap::command(text) {
            let report = if let Some((saved, request)) =
                start.continuing_snapshot().and_then(|saved| {
                    recap::Input::from_history(&saved.messages, saved.context.compaction.as_ref())
                        .map(|request| (saved, request))
                }) {
                let selection = match local_model(
                    saved_config,
                    provider,
                    model.as_deref(),
                    command_model.as_deref(),
                    model_controls,
                ) {
                    Ok(selection) => selection,
                    Err(error) => return Err(fail(&error)),
                };
                let mut config = saved.config.clone();
                config.model = selection.model;
                config.effort = selection.effort;
                match selection.backend.api_for(Some(settings)) {
                    Ok(api) => {
                        let (client, _) = model_controls.clients(selection.backend, &api, &config);
                        request.report(client.as_ref()).await
                    }
                    Err(error) => format!(
                        "Cannot generate a session recap: {}",
                        tui::safe_text(&error.to_string())
                    ),
                }
            } else {
                recap::EMPTY.to_owned()
            };
            write_recap_notice(structured_output.as_mut(), &report)
        } else if let Some(command) = usage_view::command(text) {
            let (recorded_provider, recorded, cache) =
                start
                    .continuing_snapshot()
                    .map_or(("", &[][..], None), |saved| {
                        (
                            saved.config.provider.as_str(),
                            saved.context.recorded_usage.as_slice(),
                            Some(&saved.context.prompt_cache),
                        )
                    });
            if !sdk_turn_init && let Some(output) = &mut structured_output {
                let selection = match local_model(
                    saved_config,
                    provider,
                    model.as_deref(),
                    command_model.as_deref(),
                    model_controls,
                ) {
                    Ok(selection) => selection,
                    Err(error) => return Err(fail(&error)),
                };
                let model = settings.request_model(
                    selection.backend,
                    &selection.model,
                    permission_rules.planning(),
                );
                output.init(
                    cwd,
                    &model,
                    permission_controls.name(),
                    Vec::new(),
                    streamed_input,
                    &permission_rules.additional_directories(),
                );
            }
            let usage_api = (command == "usage" && startup_backend == Backend::Anthropic)
                .then(|| startup_backend.api_for(Some(settings)).ok())
                .flatten();
            let account = usage_view::AccountUsage::load(command, usage_api.as_ref()).await;
            write_usage_notice(
                structured_output.as_mut(),
                pricing,
                recorded_provider,
                (recorded, cache),
                command,
                settings.prompt_cache_ttl(),
                account,
            )
        } else if let Some(argument) = tui::color_command(text) {
            let selection = match local_model(
                saved_config,
                provider,
                model.as_deref(),
                command_model.as_deref(),
                model_controls,
            ) {
                Ok(selection) => selection,
                Err(error) => return Err(fail(&error)),
            };
            let report = match tui::choose_color(argument) {
                Ok(Ok(color)) => {
                    let written = start.set_color(color, || {
                        let destination = save_next
                            .then(|| {
                                store
                                    .as_ref()
                                    .expect("automatic session store")
                                    .reserve(first_session_id.as_deref(), true)
                            })
                            .transpose()
                            .map_err(|error| format!("cannot reserve session: {error}"))?;
                        let path = session_path.as_deref().or_else(|| {
                            destination
                                .as_ref()
                                .map(managed_sessions::Destination::path)
                        });
                        path.map(|path| {
                            let config = SessionConfig {
                                cwd: cwd.clone(),
                                provider: selection.backend.name().into(),
                                model: selection.model.clone(),
                                effort: selection.effort.clone(),
                                permissions: permission_controls.session_name().into(),
                                compaction: compaction_allowed,
                                system: recorded_system.clone(),
                                agent: session_agent.clone(),
                            };
                            SessionResume::create_with_prompt_state(
                                path,
                                &config,
                                unrecorded_new_prompt,
                            )
                        })
                        .transpose()
                        .map_err(|error| format!("cannot create session: {error}"))
                    });
                    if let Err(error) = written {
                        return Err(fail(&error));
                    }
                    if let Some(custom) = custom_worktree.as_ref()
                        && let Err(error) = start.bind_worktree(&custom.worktree, None)
                    {
                        return Err(fail(&error));
                    }
                    if matches!(start, SessionStart::InPlace(_)) {
                        *save_next = false;
                    }
                    if cli.background_id.is_some()
                        && let (SessionStart::InPlace(saved), Some(name)) = (&mut start, &name)
                        && let Err(error) = saved.rename(name)
                    {
                        return Err(fail(&format!("cannot name the session: {error}")));
                    }
                    tui::color_report(color)
                }
                Ok(Err(notice)) => notice,
                Err(error) => return Err(fail(&error.to_string())),
            };
            if !sdk_turn_init && let Some(output) = &mut structured_output {
                output.init(
                    cwd,
                    &settings.request_model(selection.backend, &selection.model, false),
                    permission_controls.name(),
                    Vec::new(),
                    streamed_input,
                    &permission_rules.additional_directories(),
                );
            }
            write_color_notice(structured_output.as_mut(), &report)
        } else if let Some(argument) = config_controls::command(text) {
            let work = config_controls.apply_settings(argument, async |name| {
                let (report, selection) = configure_initial_model(
                    model_controls,
                    (saved_config, provider, model.as_deref()),
                    command_model,
                    model_controls::Environment::Print,
                    name,
                )
                .await;
                if selection.is_some() {
                    configured_model = selection;
                }
                report
            });
            let report = match print_input::drive_model_command(stream.as_mut(), work).await {
                Ok(report) => report,
                Err(error) => return Err(fail(&error.to_string())),
            };
            let report = if stream.is_none() {
                finish_model_switch_report(directories, report).await
            } else {
                report
            };
            if let Some(output) = &mut structured_output {
                output.set_output_style(styles.apply_live_settings());
            }
            write_config_notice(structured_output.as_mut(), &report, settings)
        } else if let Some(args) = import_config::command(text) {
            match import_config::execute(args, cwd, None).await {
                Ok(report) => write_local_notice(structured_output.as_mut(), &report),
                Err(error) => return Err(fail(&error)),
            }
        } else if plugin_reload.local_doctor(text) {
            let (history, usage, scheduled_runs) =
                start
                    .continuing_snapshot()
                    .map_or((&[][..], &[][..], &[][..]), |saved| {
                        (
                            saved.messages.as_slice(),
                            saved.context.recorded_usage.as_slice(),
                            saved.context.scheduled_runs.as_slice(),
                        )
                    });
            plugin_reload.write_doctor_report(
                structured_output.as_mut(),
                text,
                history,
                mcp_connections,
                doctor::UsageSource::Saved(usage, scheduled_runs),
            )
        } else if ide::command(text) {
            let report = ide::show(ide_session.as_ref(), cwd, false, false).await;
            write_local_notice(structured_output.as_mut(), &report)
        } else if let Some(command) = mcp::SlashCommand::parse(text) {
            if !sdk_turn_init && let Some(output) = &mut structured_output {
                let selection = match local_model(
                    saved_config,
                    provider,
                    model.as_deref(),
                    command_model.as_deref(),
                    model_controls,
                ) {
                    Ok(selection) => selection,
                    Err(error) => return Err(fail(&error)),
                };
                let model = settings.request_model(selection.backend, &selection.model, false);
                output.init(
                    cwd,
                    &model,
                    permission_controls.name(),
                    mcp_connections
                        .model_tools()
                        .iter()
                        .map(|tool| tool.spec().name)
                        .collect(),
                    streamed_input,
                    &permission_rules.additional_directories(),
                );
            }
            write_mcp_notice(structured_output.as_mut(), &command.report(mcp_connections))
        } else if let Some(command) = model_controls::Command::parse(text) {
            let mut selection = match local_model(
                saved_config,
                provider,
                model.as_deref(),
                command_model.as_deref(),
                model_controls,
            ) {
                Ok(selection) => selection,
                Err(error) => return Err(fail(&error)),
            };
            if !sdk_turn_init && let Some(output) = &mut structured_output {
                let model = settings.request_model(selection.backend, &selection.model, false);
                output.init(
                    cwd,
                    &model,
                    permission_controls.name(),
                    Vec::new(),
                    streamed_input,
                    &permission_rules.additional_directories(),
                );
            }
            let work = async {
                let report = match model_controls.command(
                    command,
                    model_controls::Environment::Print,
                    &selection,
                ) {
                    Ok(model_controls::Action::Change(choice)) => {
                        match model_controls
                            .prepare_change(
                                command,
                                &selection,
                                &choice,
                                None,
                                model_controls::Environment::Print,
                            )
                            .await
                        {
                            Ok(prepared) => {
                                let changed_model = choice.model.is_some();
                                if let Some(model) = &choice.model {
                                    if let SessionStart::InPlace(saved) = &mut start {
                                        saved.select_model(model, &choice.effective_effort)?;
                                    }
                                    *command_model = Some(model.clone());
                                }
                                let report = model_controls.accept(choice, &mut selection);
                                if changed_model {
                                    configured_model = Some(selection);
                                }
                                model_controls.complete_change(prepared, report).await
                            }
                            Err(report) => report,
                        }
                    }
                    Ok(model_controls::Action::Notice(report)) => report,
                    Ok(model_controls::Action::AutoCompact(window)) => {
                        model_controls.set_auto_compact_window(&selection, window)
                    }
                    Err(error) => return Err(error),
                };
                Ok(report)
            };
            let report = match print_input::drive_model_command(stream.as_mut(), work).await {
                Ok(Ok(report)) => report,
                Ok(Err(error)) | Err(error) => return Err(fail(&error.to_string())),
            };
            let report = if stream.is_none() {
                finish_model_switch_report(directories, report).await
            } else {
                report
            };
            write_model_notice(structured_output.as_mut(), command, &report)
        } else if let Some(all) = tui::context_command(text) {
            let saved = start.continuing_snapshot();
            let backend = provider.unwrap_or(Backend::Anthropic);
            let model =
                if auto_route && model.is_none() && command_model.is_none() && saved.is_none() {
                    "Auto (Jev)".into()
                } else {
                    match local_model(
                        saved_config,
                        provider,
                        model.as_deref(),
                        command_model.as_deref(),
                        model_controls,
                    ) {
                        Ok(selection) => settings
                            .request_model(selection.backend, &selection.model, false)
                            .into_owned(),
                        Err(error) => return Err(fail(&error)),
                    }
                };
            let empty = SessionContext::default();
            let effective_system = directories.effective_system(system);
            let view = context_view::View {
                model: &model,
                provider: saved.map_or(backend.name(), |saved| saved.config.provider.as_str()),
                system: &effective_system,
                messages: saved.map_or(&[], |saved| saved.messages.as_slice()),
                stop: saved.and_then(|saved| saved.stop.as_ref()),
                context: saved.map_or(&empty, |saved| &saved.context),
            };
            if stream.is_none()
                && let Some(output) = &mut structured_output
            {
                output.init(
                    cwd,
                    &model,
                    permission_controls.name(),
                    startup_tool_specs().map(|spec| spec.name).collect(),
                    false,
                    &permission_rules.additional_directories(),
                );
            }
            view.show(all, structured_output.as_mut())
        } else {
            local_print_notice(text, settings.compaction_disabled())
                .expect("local print command")
                .write(structured_output.as_mut())
        };
        if let Err(error) = result {
            return Err(fail(&format!(
                "cannot write the local command result: {error}"
            )));
        }
        if let Some(stream) = stream.as_mut() {
            match next_startup_sdk_input(
                stream,
                (saved_config, provider, model.as_deref()),
                (
                    &mut start,
                    &mut command_model,
                    &mut configured_model,
                    &mut name,
                ),
                model_controls,
                (system, directories, plugin_reload),
                startup_tool_specs,
                StartupInputOptions {
                    launch: early_start_hook,
                    background_input: cli.background_input.as_deref(),
                    slash_commands,
                    wake_for_peers,
                    peers: mcp_connections.peers.as_deref(),
                },
            )
            .await
            {
                Ok(Some(input)) => {
                    let (next, event) = input.into_task();
                    *task = Some(next);
                    *input_event = Some(event);
                    continue;
                }
                Ok(None)
                    if !stream.ending()
                        && (startup_schedules
                            || startup_peer_pending()
                            || stream.hooks().needs_session_start(launch_source)) =>
                {
                    break;
                }
                Ok(None) => {}
                Err(error) => return Err(fail(&error.to_string())),
            }
        }
        drop(resume_hook_start.take());
        directories
            .take_post_model_switch(model_switch_hooks::POST_WAIT)
            .await;
        return Err(match start.record_configured_model(configured_model) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail(&error),
        });
    }
    Ok(start)
}
