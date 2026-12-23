use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use noa_code_agent::SessionConfig;

use super::Flow;
use crate::background_tasks::Tasks;
use crate::goal::TurnControl;
use crate::print_output::SubagentOutput;
use crate::runtime::{Runtime, Terminal};
use crate::sdk_hooks::MainShell;
use crate::sdk_hooks::ToolHooks;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::shell_mode::BackgroundKey;
use crate::shell_mode::process::Received;
use crate::startup_input::session_start_input;
use crate::{background_tasks, ide, managed_sessions, print_input, sdk_hooks, settings, tui};

pub(super) struct TurnHooks {
    pub(super) tool_hooks: Option<ToolHooks>,
    pub(super) skill_efforts: tokio::sync::mpsc::Receiver<noa_code_tools::SkillEffortRequest>,
    pub(super) skill_shell_runtime: noa_code_tools::SkillShellRuntime,
    pub(super) shell: Arc<MainShell>,
    pub(super) turn_pause: Option<noa_code_agent::Interrupt>,
}

pub(super) struct TurnHooksContext<'a> {
    pub(super) background: &'a Tasks,
    pub(super) carried_agents: &'a mut Vec<background_tasks::agent_handoff::Carried>,
    pub(super) carried_shells: &'a mut BTreeMap<String, Vec<Received>>,
    pub(super) compact: &'a Option<String>,
    pub(super) composer: &'a mut Option<tui::Composer>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) cwd: &'a PathBuf,
    pub(super) directories: &'a DirectorySettings,
    pub(super) goal_turn: Option<TurnControl>,
    pub(super) ide_review: Option<&'a ide::Session>,
    pub(super) ide_session: &'a Option<ide::Session>,
    pub(super) installing_carried_agents: bool,
    pub(super) runtime: &'a Runtime,
    pub(super) session_config: &'a SessionConfig,
    pub(super) settings: &'a settings::Settings,
    pub(super) shell_tool: &'a Option<noa_code_tools::Bash>,
    pub(super) slash_commands: bool,
    pub(super) state: &'a ConversationState,
    pub(super) stream: &'a mut Option<print_input::Stream>,
    pub(super) subagent_output: Option<SubagentOutput>,
    pub(super) task: &'a Option<tui::Task>,
    pub(super) terminal: &'a mut Terminal,
    pub(super) tool_background_key: &'a Option<BackgroundKey>,
    pub(super) ultrathink_enabled: bool,
}

pub(super) fn prepare_turn_hooks(context: TurnHooksContext<'_>) -> Flow<TurnHooks> {
    let TurnHooksContext {
        background,
        carried_agents,
        carried_shells,
        compact,
        mut composer,
        context_files,
        cwd,
        directories,
        goal_turn,
        ide_review,
        ide_session,
        installing_carried_agents,
        runtime,
        session_config,
        settings,
        shell_tool,
        slash_commands,
        state,
        stream,
        subagent_output,
        task,
        terminal,
        tool_background_key,
        ultrathink_enabled,
    } = context;
    if let Some(hooks) = &mut terminal.tool_hooks {
        hooks.set_subagent_output(subagent_output);
        hooks.set_telemetry(terminal.telemetry.clone());
        hooks.set_ide(ide_session.clone(), ide_review.is_some());
        hooks.set_question_preferences(
            settings.question_timeout().0.duration(),
            settings.vim_preferences(),
        );
    }
    if installing_carried_agents {
        for carried in background_tasks::agent_handoff::arrivals(std::mem::take(carried_agents)) {
            let id = carried.0.id.clone();
            let shells = carried_shells.remove(&id).unwrap_or_default();
            let result = match &runtime.skill_runner {
                Some(runner) => runner.receive_agent(
                    carried,
                    shells,
                    terminal.tool_hooks.clone(),
                    Some(state.journal.usage_recorder()),
                ),
                None => noa_code_core::ToolOutput::error(
                    "Subagents are disabled in the background session.",
                ),
            };
            if result.is_error
                && let Some(output) = &mut terminal.structured_output
            {
                output.event(serde_json::json!({
                    "type":"system","subtype":"task_notification","task_id":id,"status":"failed",
                    "summary": format!("Carried subagent could not be resumed. {}", result.content),
                }));
            }
        }
        return Flow::NextTurn;
    }
    let sdk = stream
        .as_ref()
        .filter(|stream| stream.hooks().has_compaction_hooks())
        .map(|stream| sdk_hooks::CompactSdk {
            hooks: stream.hooks().clone(),
            host: stream.mcp_host(),
        });
    terminal.compaction_hooks = (sdk.is_some()
        || directories.has_compaction_prompt()
        || directories.awaiting_main_agent_compaction()
        || directories.has_compaction_hooks()
        || directories.has_start_hooks(sdk_hooks::StartSource::Compact))
    .then(|| sdk_hooks::CompactionHooks {
        input: session_start_input(
            &terminal
                .structured_output
                .as_ref()
                .map(|output| output.session_id().to_owned())
                .or_else(|| directories.session_id())
                .unwrap_or_default(),
            cwd,
            &state.journal,
            &runtime.permissions,
            session_config,
        ),
        sdk,
        directories: directories.clone(),
        cwd: cwd.clone(),
        files: context_files.clone(),
        prompt_id: managed_sessions::random_session_id().ok(),
    });
    let tool_hooks = terminal.tool_hooks.clone();
    let (effort_requests, skill_efforts) = tokio::sync::mpsc::channel(1);
    let skill_shell_runtime = noa_code_tools::SkillShellRuntime {
        bash: shell_tool.clone(),
        disabled: directories.skill_shell_disabled(),
        guard: tool_hooks
            .as_ref()
            .cloned()
            .map(|hooks| Arc::new(hooks) as Arc<dyn noa_code_tools::SkillShellGuard>),
        register_hooks: tool_hooks
            .as_ref()
            .map(sdk_hooks::ToolHooks::skill_hook_registrar),
        effort_requests: Some(effort_requests),
    };
    let shell_id = terminal
        .structured_output
        .as_ref()
        .map(|output| output.session_id().to_owned())
        .or_else(|| directories.session_id())
        .unwrap_or_default();
    let shell = Arc::new(sdk_hooks::MainShell {
        directories: directories.clone(),
        input: session_start_input(
            &shell_id,
            cwd,
            &state.journal,
            &runtime.permissions,
            session_config,
        ),
        sdk: stream
            .as_ref()
            .map(|stream| (stream.hooks().clone(), stream.mcp_host())),
    });
    let turn_pause = (composer.is_some()
        && compact.is_none()
        && task.as_ref().is_none_or(|task| task.scheduled.is_none())
        && background.handoff_stops().is_some())
    .then(noa_code_agent::Interrupt::default);
    terminal.turn_pause = turn_pause.clone();
    terminal.pending_inputs = composer
        .as_ref()
        .and_then(tui::Composer::turn_inputs)
        .map(|inputs| (inputs, directories.clone(), ultrathink_enabled));
    if let Some(composer) = &mut composer {
        composer.turn_pause = turn_pause.clone();
        composer.goal_turn = goal_turn.clone();
        composer.bind_recall_recorder(&state.journal);
    }
    if let Some(stream) = stream.as_mut() {
        stream.bind_recall_recorder(&state.journal);
        stream.configure_goal_turn(goal_turn);
        if compact.is_none() {
            terminal.worker_turn_queue = stream.configure_turn_queue(
                slash_commands,
                directories.clone(),
                tool_background_key.clone(),
            );
        }
    }
    Flow::Proceed(TurnHooks {
        tool_hooks,
        skill_efforts,
        skill_shell_runtime,
        shell,
        turn_pause,
    })
}
