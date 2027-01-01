use std::io::{self};
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::process::ExitCode;

use noa_code_agent::SessionConfig;

use super::selection;
use crate::launch::options::LaunchCli;
use crate::launch::turns::Flow;
use crate::mcp::Connections;
use crate::plugin_reload::PluginReload;
use crate::providers::Api;
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::runtime::{Runtime, Terminal, TurnInterrupt};
use crate::sdk_hooks::StartSource;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::startup_input::{
    apply_session_start_feedback, background_name_recorder, background_rename, session_start_input,
};
use crate::{ide, model_controls, print_input, providers, sdk_hooks, settings, tui};

pub(super) struct SessionStartHookContext<'a, 'b, 'c, F> {
    pub(super) api: &'a Api,
    pub(super) cli: &'a LaunchCli,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) cwd: &'a PathBuf,
    pub(super) directories: &'a DirectorySettings,
    pub(super) input_event: &'a mut Option<(Option<String>, serde_json::Value)>,
    pub(super) mcp_connections: &'a Connections,
    pub(super) model_controls: &'a mut model_controls::Controls<'b>,
    pub(super) pending_clear: &'a mut Option<(&'c str, Option<String>)>,
    pub(super) pending_session_start: &'a mut Option<StartSource>,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) prepare_turn_init: &'a F,
    pub(super) provider: Backend,
    pub(super) resume_hook_start: &'a mut Option<tokio::sync::oneshot::Sender<()>>,
    pub(super) runtime: &'a mut Runtime,
    pub(super) session_config: &'a mut SessionConfig,
    pub(super) settings: &'a settings::Settings,
    pub(super) slash_commands: bool,
    pub(super) state: &'a mut ConversationState,
    pub(super) stream: &'a mut print_input::Stream,
    pub(super) task: &'a mut Option<tui::Task>,
    pub(super) terminal: &'a mut Terminal,
}

pub(super) async fn run_session_start_hooks<F>(
    context: SessionStartHookContext<'_, '_, '_, F>,
) -> ControlFlow<Flow>
where
    F: Fn(&mut Terminal, &Runtime, &SessionConfig, &model_controls::Controls<'_>, &providers::Api),
{
    let SessionStartHookContext {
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
    } = context;
    if let Some(source) = pending_session_start.take()
        && (stream.hooks().needs_session_start(source)
            || directories.needs_session_start(source)
            || pending_clear.is_some())
    {
        let output = terminal.structured_output.as_ref().expect("stream output");
        let input = session_start_input(
            output.session_id(),
            cwd,
            &state.journal,
            &runtime.permissions,
            session_config,
        );
        let recorder = state.journal.model_recorder();
        let rename = background_name_recorder(&state.journal, cli.background_input.as_deref());
        let before = model_controls.selection_snapshot(session_config);
        let (model, effort) = (&mut session_config.model, &mut session_config.effort);
        let hooks = stream.hooks().clone();
        let host = stream.mcp_host();
        let interrupt = TurnInterrupt::protocol();
        let token = interrupt.token();
        let feedback = stream
            .while_running(
                sdk_hooks::start_session(
                    directories,
                    cwd,
                    input,
                    source,
                    Some((&hooks, &host)),
                    Some(token),
                ),
                token,
                &mut io::stdout(),
                Some((plugin_reload, !state.history.0.is_empty())),
                false,
                async |request| {
                    if let Some(response) = background_rename(request, &rename) {
                        return response;
                    }
                    selection::IdleRequests {
                        agent: &runtime.agent,
                        api,
                        background_input: cli.background_input.as_deref(),
                        history: &state.history.0,
                        journal: &state.journal,
                        model_controls,
                        peers: mcp_connections.peers.as_deref(),
                        provider,
                        slash_commands,
                        terminal,
                    }
                    .answer(request, (model, effort), &recorder)
                    .await
                    .response
                },
            )
            .await;
        if let Some(ready) = resume_hook_start.take() {
            let _ = ready.send(());
        }
        if stream.ending() {
            terminal.finish_background().await;
            return ControlFlow::Break(Flow::Exit(ExitCode::SUCCESS));
        }
        selection::apply_changed_selection(
            &before,
            (provider, api),
            model_controls,
            runtime,
            session_config,
            settings,
            terminal,
        );
        let initial_message =
            apply_session_start_feedback(feedback, terminal, &mut state.journal, context_files);
        if let Some((command, uuid)) = pending_clear.take() {
            prepare_turn_init(terminal, runtime, session_config, model_controls, api);
            let output = terminal.structured_output.as_mut().expect("stream output");
            if let Err(error) = output
                .replay_input()
                .and_then(|()| output.finish_local("", Some(command)))
            {
                return ControlFlow::Break(Flow::Exit(fail(&format!(
                    "cannot write the result: {error}"
                ))));
            }
            if let Some(uuid) = uuid {
                output.command_lifecycle(&uuid, "completed");
            }
        }
        if let Some(message) = initial_message {
            if let Some((uuid, content)) = input_event.take() {
                stream.queue_read_input(task.take().expect("stream turn task"), uuid, content);
            }
            stream.queue_initial_message(message, ide::PromptSelection::Submitted(None));
        }
    }
    ControlFlow::Continue(())
}
