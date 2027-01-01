use noa_code_agent::{SavedSession, SessionConfig, TaskInput};
use noa_code_core::StopReason;

use crate::providers::{Api, Backend, SelectedModel, requires_explicit_model};
use crate::{model_controls, model_switch_hooks, print_output, sessions, settings, tui};

pub(crate) const HANDOFF_DEFAULT_TASK: &str =
    "Continue the unfinished work from the earlier requests, then report what was done.";

pub(crate) fn handoff_brief(
    messages: &[noa_code_core::Message],
    stop: Option<&StopReason>,
    inputs: &[Option<TaskInput>],
) -> String {
    let tasks = sessions::user_tasks(messages, inputs);
    match inputs.first().and_then(Option::as_ref) {
        Some(input) => {
            noa_code_agent::handoff_brief_from(&tasks, messages, stop, input.handoff.as_deref())
        }
        None => noa_code_agent::handoff_brief(&tasks, messages, stop),
    }
}

pub(crate) fn startup_model(
    settings: &settings::Settings,
    (request, agent): (Option<String>, Option<&str>),
    saved: Option<&SessionConfig>,
    (apply_policy, keep_bound_model): (bool, bool),
    output: Option<&mut print_output::Output>,
) -> Result<Option<String>, String> {
    if request.is_none()
        && let Some(model) = agent.filter(|model| requires_explicit_model(model))
    {
        return Err(format!(
            "the agent model requires an explicit --model {}",
            tui::safe_text(model)
        ));
    }
    let model = request.or_else(|| agent.map(str::to_owned));
    if !apply_policy {
        return Ok(model);
    }
    if let Some(saved) = saved.filter(|_| keep_bound_model) {
        let model = model.as_deref().map(|name| settings.session_model_id(name));
        if model.as_deref().is_some_and(|name| {
            name != saved.model && !settings.same_haiku_selection(name, &saved.model)
        }) {
            return Err(
                "the working directory and model settings must match the saved session".into(),
            );
        }
        let resolved = settings.request_model(Backend::Anthropic, &saved.model, false);
        if !settings.allows_model(&resolved) {
            let default = settings.default_session_model()?;
            if default != resolved {
                if output.is_none() {
                    settings::report_model_restriction(&saved.model, &default);
                }
                return Ok(Some(default));
            }
        }
        return Ok(model);
    }
    let report = |requested: &str, effective: &str| {
        print_output::startup_model_restriction(output, requested, effective);
    };
    if let Some(saved) = saved {
        return settings.resume_model(&saved.model, model.as_deref(), report);
    }
    match model {
        Some(name) => settings
            .launch_model_with_restriction(&name, report)
            .map(Some),
        None => settings.model_with_restriction(report),
    }
}

pub(crate) fn note_startup_model_restore(
    hooks: &model_switch_hooks::ModelSwitchHooks,
    settings: &settings::Settings,
    selected: &SelectedModel,
    saved: &SavedSession,
    (previous, launch_planning): (Option<String>, bool),
    after_session_start: Option<tokio::sync::oneshot::Receiver<()>>,
) {
    let planning = settings.permissions.planning();
    let effective =
        |model| model_switch_hooks::effective_model(settings, selected.backend, model, planning);
    if effective(&selected.model) != effective(&saved.config.model) {
        return;
    }
    let previous = previous.or_else(|| {
        if !saved
            .messages
            .iter()
            .any(|message| message.role == noa_code_core::Role::Assistant)
        {
            return None;
        }
        let default = settings.model_with_restriction(|_, _| {}).ok()?;
        let model = selected.backend.model(default).ok()?;
        Some(model_switch_hooks::effective_model(
            settings,
            selected.backend,
            &model,
            launch_planning,
        ))
    });
    if let Some(previous) = previous {
        hooks.resumed(
            settings,
            selected.backend,
            &previous,
            &saved.config.model,
            after_session_start,
        );
    }
}

pub(crate) fn resolve_execution_model(
    saved: Option<&SessionConfig>,
    cwd: &std::path::Path,
    provider: Option<Backend>,
    model: Option<String>,
    effort: Option<String>,
    no_compaction: bool,
) -> Result<(SelectedModel, bool), String> {
    if let Some(config) = saved {
        let model_matches = config.provider == "anthropic"
            || model.as_deref().is_none_or(|model| model == config.model);
        if config.cwd != cwd
            || provider.is_some_and(|provider| provider.name() != config.provider)
            || !model_matches
            || effort.is_some_and(|effort| effort != "ultracode" && effort != config.effort)
            || no_compaction && config.compaction
        {
            return Err(
                "the working directory and model settings must match the saved session".into(),
            );
        }
        if model.is_none() && requires_explicit_model(&config.model) {
            return Err(format!(
                "this session uses a premium model; resume with --model {} to opt in",
                tui::safe_text(&config.model)
            ));
        }
        let provider = match config.provider.as_str() {
            "anthropic" => Backend::Anthropic,
            "openai" => Backend::Openai,
            _ => return Err("unknown provider in saved session".into()),
        };
        return Ok((
            SelectedModel {
                backend: provider,
                model: provider.model(model.or_else(|| Some(config.model.clone())))?,
                effort: config.effort.clone(),
            },
            config.compaction,
        ));
    }
    let provider = provider.unwrap_or(Backend::Anthropic);
    Ok((
        SelectedModel {
            backend: provider,
            model: provider.model(model)?,
            effort: match effort.as_deref() {
                Some("ultracode") => "xhigh".into(),
                _ => effort.unwrap_or_else(|| "high".into()),
            },
        },
        !no_compaction,
    ))
}

pub(crate) fn chosen_backend(provider: Option<Backend>, saved: Option<&SessionConfig>) -> Backend {
    provider.unwrap_or_else(|| {
        if saved.is_some_and(|config| config.provider == "openai") {
            Backend::Openai
        } else {
            Backend::Anthropic
        }
    })
}

pub(crate) fn local_model_with_api(
    provider: Option<Backend>,
    command_model: Option<&str>,
    controls: &model_controls::Controls<'_>,
    settings: &settings::Settings,
) -> Result<(SelectedModel, Api), String> {
    let selection = local_model(None, provider, None, command_model, controls)?;
    let api = selection.backend.api_for(Some(settings))?;
    Ok((selection, api))
}

pub(crate) fn local_model(
    saved: Option<&SessionConfig>,
    provider: Option<Backend>,
    model: Option<&str>,
    command_model: Option<&str>,
    controls: &model_controls::Controls<'_>,
) -> Result<SelectedModel, String> {
    let provider = chosen_backend(provider, saved);
    let model = provider.model(
        command_model
            .or(model)
            .or_else(|| saved.map(|config| config.model.as_str()))
            .map(str::to_owned),
    )?;
    let effort = if command_model.is_none()
        && controls.session_effort.borrow().is_none()
        && !controls.launch_ultracode
        && !controls.has_sdk_effort()
        && let Some(config) = saved
        && model == config.model
    {
        config.effort.clone()
    } else {
        controls.effective_effort(provider, &model, None, "high")
    };
    Ok(SelectedModel {
        backend: provider,
        model,
        effort,
    })
}

pub(crate) async fn configure_initial_model(
    controls: &mut model_controls::Controls<'_>,
    (saved, provider, model): (Option<&SessionConfig>, Option<Backend>, Option<&str>),
    command_model: &mut Option<String>,
    environment: model_controls::Environment,
    argument: Option<&str>,
) -> (String, Option<SelectedModel>) {
    let mut selection =
        match local_model(saved, provider, model, command_model.as_deref(), controls) {
            Ok(selection) => selection,
            Err(error) => return (error, None),
        };
    let command = model_controls::Command::configure_model(argument);
    match controls.command(command, environment, &selection) {
        Ok(model_controls::Action::Change(choice)) => {
            let prepared = match controls
                .prepare_change(command, &selection, &choice, None, environment)
                .await
            {
                Ok(prepared) => prepared,
                Err(report) => return (report, None),
            };
            *command_model = choice.model.clone();
            let report = controls.accept(choice, &mut selection);
            (
                controls.complete_change(prepared, report).await,
                Some(selection),
            )
        }
        Ok(model_controls::Action::Notice(report)) => (report, None),
        Ok(model_controls::Action::AutoCompact(_)) => unreachable!("model selection command"),
        Err(error) => (tui::safe_text(&error.to_string()), None),
    }
}

pub(crate) async fn finish_model_switch_report(
    directories: &settings::DirectorySettings,
    mut report: String,
) -> String {
    if let Some(output) = directories
        .take_post_model_switch(model_switch_hooks::POST_WAIT)
        .await
    {
        for message in output.messages {
            report.push('\n');
            report.push_str(&message);
        }
    }
    report
}
