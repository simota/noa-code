use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};

use noa_code_agent::SessionConfig;

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::providers::{Api, Backend, SelectedModel};
use crate::run_exit::{fail, fail_run};
use crate::runtime::Terminal;
use crate::{background_tasks, model_access, model_controls, settings, tool_selection, tui};

pub(super) struct FinalModel {
    pub(super) provider: Backend,
    pub(super) model: String,
    pub(super) effort: String,
}

pub(super) struct FinalModelContext<'a, 'b> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a LaunchCli,
    pub(super) cwd: &'a PathBuf,
    pub(super) settings: &'a settings::Settings,
    pub(super) saved_config: Option<&'a SessionConfig>,
    pub(super) selection: SelectedModel,
    pub(super) command_model: Option<String>,
    pub(super) access_request: &'a Option<String>,
    pub(super) worker_api_is_configured: bool,
    pub(super) use_routing: bool,
    pub(super) api: &'a mut Api,
    pub(super) terminal: &'a mut Terminal,
    pub(super) model_controls: &'a mut model_controls::Controls<'b>,
    pub(super) session_model_selection: &'a Arc<RwLock<(String, String)>>,
    pub(super) tool_selection: &'a tool_selection::Selection,
    pub(super) background: &'a background_tasks::Tasks,
}

pub(super) async fn finalize_model(
    context: FinalModelContext<'_, '_>,
) -> Result<FinalModel, ExitCode> {
    let FinalModelContext {
        options,
        cli,
        cwd,
        settings,
        saved_config,
        mut selection,
        command_model,
        access_request,
        worker_api_is_configured,
        use_routing,
        api,
        terminal,
        model_controls,
        session_model_selection,
        tool_selection,
        background,
    } = context;
    let LaunchOptions {
        interactive,
        streamed_input,
        suggest_prompt,
        explorer,
        bare,
        ..
    } = *options;
    let changed_model =
        command_model.is_some() || saved_config.is_some_and(|saved| saved.model != selection.model);
    if let Some(model) = command_model {
        selection.model = model;
    }
    let provider = selection.backend;
    if !worker_api_is_configured {
        provider.configure_request(api, settings);
    }
    if provider == Backend::Anthropic {
        if interactive || streamed_input || suggest_prompt {
            api.rate_limits = Some(Default::default());
        }
        api.telemetry = terminal
            .telemetry
            .anthropic_observer("repl_main_thread", settings.managed_plugins.model_pricing());
        terminal.telemetry_api_base = Some(api.base.clone());
        api.model_diagnostics = model_controls
            .model_diagnostics
            .clone()
            .or(api.model_diagnostics.take());
        model_controls.set_model_availability(api);
    }
    if !explorer && !bare {
        settings.configure_model_hooks(
            provider,
            Some(api.clone()),
            background.spend().clone(),
            (cwd, tool_selection),
            session_model_selection.clone(),
        );
    }
    if provider == Backend::Anthropic
        && settings::is_opus_plan(&selection.model)
        && settings.opus_plan_models().is_none()
    {
        eprintln!("Model opusplan is unavailable in the active settings. Using the default model.");
        match settings.default_session_model() {
            Ok(model) => selection.model = model,
            Err(error) => return Err(fail(&error)),
        }
    }
    if provider == Backend::Anthropic
        && !explorer
        && saved_config.is_none()
        && let Some(plan) = model_access::Plan::for_launch(settings, access_request.as_deref())
        && plan.is_default(&selection.model)
    {
        if let Some(fallback) = plan.check_at_startup(settings, api).await {
            eprintln!(
                "{}",
                tui::safe_text(&model_access::notice(&fallback, &selection.model))
            );
            selection.model = fallback;
        }
        model_controls.model_access = Some(plan);
    }
    if !explorer
        && (saved_config.is_none()
            || changed_model
            || model_controls.launch_ultracode
            || model_controls.session_effort.borrow().is_some()
            || model_controls.has_sdk_effort())
    {
        selection.effort = if use_routing && !changed_model {
            model_controls.routed_effort(provider, &selection.model, &selection.effort)
        } else {
            model_controls.effective_effort(provider, &selection.model, None, "high")
        };
    }
    let SelectedModel { model, effort, .. } = selection;
    terminal.advisor_availability = Some(api.advisor_availability.clone());
    if settings.flag_advisor_model.is_some()
        && settings
            .advisor_model()
            .is_ok_and(|advisor| advisor.is_some())
    {
        let supports_model = |model: &str| {
            noa_code_anthropic::advisor_rank(
                settings.model_behavior_reference(&settings.main_model_id(model)),
            )
            .is_some()
        };
        let supported = if settings::is_opus_plan(&model) {
            settings
                .opus_plan_models()
                .is_some_and(|(opus, sonnet)| supports_model(&opus) && supports_model(&sonnet))
        } else {
            supports_model(&model)
        };
        if provider != Backend::Anthropic || !api.supports_advisor() || !supported {
            if cli.background_input.is_none() {
                return Err(fail_run(
                    terminal,
                    "The selected provider or main model does not support --advisor.",
                ));
            }
            settings.set_session_advisor(None);
        }
    }
    if let Some(hooks) = &model_controls.switch_hooks {
        hooks.select(provider, &model);
    }
    *session_model_selection
        .write()
        .expect("session model selection") = (model.clone(), effort.clone());
    model_controls.subagent_model = Some(session_model_selection.clone());
    Ok(FinalModel {
        provider,
        model,
        effort,
    })
}
