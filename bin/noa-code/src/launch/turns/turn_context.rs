use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::SessionConfig;
use noa_code_core::StopReason;

use super::super::options::LaunchCli;
use crate::background_tasks::Tasks;
use crate::goal::TurnControl;
use crate::providers::Api;
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::runtime::{IdleModel, Runtime, Terminal, TurnInterrupt};
use crate::sessions::ConversationState;
use crate::side_questions::WorkingContext;
use crate::tui::ResponseLine;
use crate::{goal, model_controls, settings, side_questions, tui};

pub(super) struct TurnContext {
    pub(super) handoff: Option<String>,
    pub(super) interrupt: Option<TurnInterrupt>,
    pub(super) already_full: bool,
    pub(super) goal_turn: Option<TurnControl>,
    pub(super) interactive_suggestions: bool,
    pub(super) suggestion_preference: Option<bool>,
    pub(super) pre_tokens: Option<u64>,
    pub(super) response_line: ResponseLine,
    pub(super) transcript: Option<tui::transcript::Live>,
    pub(super) side_context: Option<WorkingContext>,
}

pub(super) struct TurnContextContext<'a> {
    pub(super) api: &'a Api,
    pub(super) attached_side: &'a Option<side_questions::attached::Worker>,
    pub(super) background: &'a Tasks,
    pub(super) cli: &'a LaunchCli,
    pub(super) compact: &'a Option<String>,
    pub(super) composer: &'a Option<tui::Composer>,
    pub(super) interactive_terminal: bool,
    pub(super) model_controls: &'a model_controls::Controls<'a>,
    pub(super) pending_handoff: &'a mut Option<String>,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) provider: Backend,
    pub(super) runtime: &'a mut Runtime,
    pub(super) session_config: &'a SessionConfig,
    pub(super) settings: &'a settings::Settings,
    pub(super) slash_commands: bool,
    pub(super) state: &'a ConversationState,
    pub(super) streamed_input: bool,
    pub(super) suggest_prompt: bool,
    pub(super) task: &'a Option<tui::Task>,
    pub(super) terminal: &'a mut Terminal,
    pub(super) terminal_can_suggest: bool,
}

pub(super) fn prepare_turn_context(
    context: TurnContextContext<'_>,
) -> Result<TurnContext, ExitCode> {
    let TurnContextContext {
        api,
        attached_side,
        background,
        cli,
        compact,
        composer,
        interactive_terminal,
        model_controls,
        pending_handoff,
        permission_rules,
        provider,
        runtime,
        session_config,
        settings,
        slash_commands,
        state,
        streamed_input,
        suggest_prompt,
        task,
        terminal,
        terminal_can_suggest,
    } = context;
    let handoff = task
        .as_ref()
        .filter(|_| compact.is_none())
        .and_then(|_| pending_handoff.take());
    let interrupt = if streamed_input {
        Some(TurnInterrupt::protocol())
    } else if interactive_terminal {
        match TurnInterrupt::start() {
            Ok(interrupt) => Some(interrupt),
            Err(error) => return Err(fail(&format!("cannot listen for an interrupt: {error}"))),
        }
    } else {
        None
    };
    let already_full = state.history.1 == Some(StopReason::ContextExceeded);
    let evaluator = if slash_commands
        && terminal.goal.active()
        && settings.allows_session_goal()
        && compact.is_none()
    {
        match settings.hook_model(provider, None, &session_config.model) {
            Ok(model) => Some(goal::Evaluator {
                client: provider.hook_client(api.clone(), model.clone()),
                model,
                spend: background.spend().clone(),
                usage: state.journal.usage_recorder(),
            }),
            Err(error) => {
                eprintln!("Goal paused: {}", tui::safe_text(&error));
                None
            }
        }
    } else {
        None
    };
    if task.as_ref().is_some_and(tui::Task::is_user_prompt) {
        terminal.goal.user_prompt();
    }
    terminal.goal.configure_checkins(
        settings
            .model_environment("CLAUDE_CODE_GOAL_CHECKIN_MINUTES")
            .as_deref(),
        interactive_terminal || cli.background_input.is_some(),
    );
    terminal.goal.prepare(evaluator, state.history.0.len());
    let goal_control = (slash_commands
        && settings.allows_session_goal()
        && (composer.is_some() || cli.background_input.is_some()))
    .then_some(if compact.is_some() {
        goal::TurnControlMode::StatusOnly
    } else {
        goal::TurnControlMode::Interactive
    });
    let goal_turn = terminal
        .goal
        .begin_turn_control(goal_control, state.journal.context());
    terminal.set_file_read_window(
        settings.model_context_window(&settings.request_model(
            provider,
            &session_config.model,
            permission_rules.planning(),
        )),
        provider == Backend::Anthropic,
    );
    terminal.prepare_idle_compaction(
        (compact.is_none()
            && interactive_terminal
            && provider == Backend::Anthropic
            && settings.prompt_cache_ttl() == noa_code_anthropic::CacheTtl::OneHour)
            .then(|| IdleModel::new(&runtime.agent, session_config, model_controls.thinking())),
    );
    let interactive_suggestions = terminal_can_suggest
        && settings.prompt_suggestion_preference().0
        && composer
            .as_ref()
            .is_none_or(|composer| !composer.viewing_teammate());
    let suggestion_preference = (suggest_prompt || interactive_suggestions)
        .then(|| settings.prompt_suggestion_override())
        .flatten();
    terminal.prepare_prompt_suggestions(
        (suggest_prompt || interactive_suggestions)
            && suggestion_preference != Some(false)
            && cli.background_input.is_none()
            && provider == Backend::Anthropic
            && task.as_ref().is_some_and(tui::Task::is_user_prompt)
            && !permission_rules.planning(),
    );
    let pre_tokens = state.journal.context().usage.as_ref().and_then(|usage| {
        usage
            .input_tokens
            .map(|input| input.saturating_add(usage.output_tokens.unwrap_or_default()))
    });
    let response_line = terminal.response_line.clone();
    let transcript = composer
        .as_ref()
        .map(|composer| composer.live_transcript(state, task.as_ref()));
    terminal.transcript = transcript.clone();
    runtime.agent.additional_directories = permission_rules.additional_directories();
    let side_context = (slash_commands && (composer.is_some() || attached_side.is_some()))
        .then(|| side_questions::WorkingContext::new(&state.history.0, state.journal.compaction()));
    terminal.side_context = side_context.clone();
    if let (Some(side), Some(context)) = (&attached_side, &side_context) {
        let (client, _) = model_controls.clients(provider, api, session_config);
        side.configure(side_questions::attached::Context {
            messages: context.clone(),
            system: runtime.agent.system_prompt().into_owned(),
            response_language_instruction: runtime.agent.response_language_instruction(),
            retry: runtime.agent.retry,
            client: Arc::from(client),
            active_models: Some(terminal.request_models.clone()),
        });
    }
    Ok(TurnContext {
        handoff,
        interrupt,
        already_full,
        goal_turn,
        interactive_suggestions,
        suggestion_preference,
        pre_tokens,
        response_line,
        transcript,
        side_context,
    })
}
