use std::io;
use std::path::{Path, PathBuf};

use noa_code_agent::{SessionConfig, SessionContext, normalize_session_name};
use noa_code_tools::ClaudePermissionMode;

use crate::launch_model::local_model;
use crate::plugin_reload::PluginReload;
use crate::providers::{Backend, SelectedModel};
use crate::runtime::Terminal;
use crate::session_start::SessionStart;
use crate::session_status::attached_session_status;
use crate::{
    background_sessions, context_view, managed_sessions, model_controls, peer_messaging,
    permission_controls, print_input, print_output, sdk_hooks, settings,
};

pub(crate) struct StartupInputOptions<'a> {
    pub(crate) launch: Option<(sdk_hooks::StartSource, bool)>,
    pub(crate) background_input: Option<&'a Path>,
    pub(crate) slash_commands: bool,
    pub(crate) wake_for_peers: bool,
    pub(crate) peers: Option<&'a peer_messaging::Session>,
}

pub(crate) async fn next_startup_sdk_input<I: Iterator<Item = noa_code_core::ToolSpec>>(
    stream: &mut print_input::Stream,
    (saved, provider, model): (Option<&SessionConfig>, Option<Backend>, Option<&str>),
    (start, command, configured, name): (
        &mut SessionStart<'_>,
        &mut Option<String>,
        &mut Option<SelectedModel>,
        &mut Option<String>,
    ),
    controls: &model_controls::Controls<'_>,
    (system, directories, reload): (&str, &settings::DirectorySettings, &PluginReload<'_>),
    tools: impl Fn() -> I,
    StartupInputOptions {
        launch,
        background_input,
        slash_commands,
        wake_for_peers,
        peers,
    }: StartupInputOptions<'_>,
) -> io::Result<Option<print_input::UserInput>> {
    loop {
        background_sessions::activity(background_input, "idle")?;
        let result = stream
            .next_input(
                &mut io::stdout(),
                async |request| {
                    let start = &mut *start;
                    let command = &mut *command;
                    let configured = &mut *configured;
                    if let Some(response) = background_rename(request, |new_name| {
                        match start {
                            SessionStart::InPlace(saved) => saved.rename(new_name)?,
                            _ => background_sessions::save_provisional_name(
                                background_input.expect("background input"),
                                new_name,
                            )?,
                        }
                        *name = Some(new_name.to_owned());
                        Ok(())
                    }) {
                        return response;
                    }
                    if request["subtype"] == "set_max_thinking_tokens" {
                        return print_input::SessionResponse::Ack(
                            controls.select_sdk_thinking(request).map(|_| ()),
                        );
                    }
                    let selection =
                        local_model(saved, provider, model, command.as_deref(), controls);
                    if slash_commands && request["subtype"] == background_sessions::MODEL_PICKER {
                        return print_input::SessionResponse::ModelPicker(
                            async {
                                let request = model_controls::ModelPickerRequest::parse(request)?;
                                let mut selection = match configured.as_ref() {
                                    Some(configured) => SelectedModel {
                                        backend: configured.backend,
                                        model: configured.model.clone(),
                                        effort: configured.effort.clone(),
                                    },
                                    None => selection?,
                                };
                                let model = selection.model.clone();
                                let effort = selection.effort.clone();
                                let reply = controls
                                    .attached_picker(
                                        request,
                                        (
                                            selection.backend,
                                            &mut selection.model,
                                            &mut selection.effort,
                                        ),
                                        |model, effort| match start {
                                            SessionStart::InPlace(saved) => {
                                                saved.select_model(model, effort)
                                            }
                                            _ => Ok(()),
                                        },
                                    )
                                    .await?;
                                if selection.model != model {
                                    *command = Some(selection.model.clone());
                                }
                                if selection.model != model || selection.effort != effort {
                                    *configured = Some(selection);
                                }
                                Ok(reply)
                            }
                            .await,
                        );
                    }
                    if slash_commands && request["subtype"] == background_sessions::SESSION_STATUS {
                        return match selection {
                            Ok(selection) => attached_session_status(
                                request,
                                (selection.backend, &selection.model),
                                controls,
                                None,
                                background_input,
                                peers,
                            )
                            .expect("attached status request"),
                            Err(error) => print_input::SessionResponse::Context(Err(error)),
                        };
                    }
                    if print_input::settings_request_needs_model(request) {
                        let model = selection.ok().map(|selection| {
                            controls.sdk_applied_model(
                                selection.backend,
                                &selection.model,
                                &selection.effort,
                            )
                        });
                        return print_input::SessionResponse::AppliedModel(model);
                    }
                    if request["subtype"] == "get_context_usage" {
                        return match selection {
                            Ok(selection) => {
                                let snapshot = start.continuing_snapshot();
                                let empty = SessionContext::default();
                                let data = context_view::Snapshot::from_history(
                                    &directories.effective_system(system),
                                    tools(),
                                    snapshot.map_or(&[], |saved| saved.messages.as_slice()),
                                    snapshot.map_or(&empty, |saved| &saved.context),
                                );
                                data.query(
                                    request,
                                    controls.context_window(selection.backend, &selection.model),
                                    (selection.backend, None, controls.thinking()),
                                )
                            }
                            Err(error) => print_input::SessionResponse::Context(Err(error)),
                        };
                    }
                    let result = async {
                        let mut selection =
                            selection.map_err(|message| print_output::SdkModelError {
                                code: "catalog_unknown",
                                message,
                                model: None,
                            })?;
                        let current = selection.model.clone();
                        let current_effort = selection.effort.clone();
                        let response = controls
                            .select_sdk_model(
                                (
                                    selection.backend,
                                    &mut selection.model,
                                    &mut selection.effort,
                                ),
                                request,
                                None,
                                |model, effort| match start {
                                    SessionStart::InPlace(saved) => {
                                        saved.select_model(model, effort)
                                    }
                                    _ => Ok(()),
                                },
                            )
                            .await?;
                        if selection.model != current {
                            *command = Some(selection.model.clone());
                        }
                        if selection.model != current || selection.effort != current_effort {
                            *configured = Some(selection);
                        }
                        Ok(response)
                    }
                    .await;
                    print_input::SessionResponse::Model(result)
                },
                launch,
                wake_for_peers,
            )
            .await?;
        if result.is_some() {
            background_sessions::activity(background_input, "busy")?;
        }
        if result.is_some()
            || !stream
                .apply_reload(
                    reload,
                    start
                        .continuing_snapshot()
                        .is_some_and(|saved| !saved.messages.is_empty()),
                    &mut io::stdout(),
                )
                .await?
        {
            return Ok(result);
        }
    }
}

pub(crate) fn session_start_input(
    id: &str,
    cwd: &Path,
    journal: &noa_code_agent::SessionJournal,
    permissions: &permission_controls::Controls,
    config: &SessionConfig,
) -> serde_json::Value {
    let mut input = serde_json::json!({
        "session_id": id,
        "transcript_path": sdk_transcript_path(id, journal.path()),
        "cwd": cwd,
        "permission_mode": permissions.active_mode().unwrap_or(ClaudePermissionMode::Manual).name(),
        "model": config.model,
    });
    if let Some(agent) = &config.agent {
        input["agent_type"] = serde_json::json!(agent.name);
    }
    if let Some(title) = journal.name() {
        input["session_title"] = serde_json::json!(title);
    }
    input
}

pub(crate) fn apply_session_start_feedback(
    mut feedback: sdk_hooks::StartFeedback,
    terminal: &mut Terminal,
    journal: &mut noa_code_agent::SessionJournal,
    context_files: &noa_code_tools::ContextFiles,
) -> Option<String> {
    if let Some(title) = &feedback.title
        && let Err(error) = journal.rename(title)
    {
        feedback.notices.push(serde_json::json!({
            "type":"system","subtype":"informational","level":"warning",
            "content":format!("SessionStart could not set the session title: {error}")
        }));
    }
    terminal.apply_session_start_context(
        feedback.context,
        feedback.notices,
        feedback.reload_skills,
        context_files,
    );
    feedback.initial_message
}

pub(crate) fn sdk_transcript_path(session: &str, actual: Option<&Path>) -> PathBuf {
    actual
        .map(Path::to_owned)
        .or_else(|| {
            managed_sessions::Store::from_environment()
                .ok()
                .map(|store| store.transcript_path(session, true))
        })
        .unwrap_or_default()
}

pub(crate) fn background_rename(
    request: &serde_json::Value,
    write: impl FnOnce(&str) -> io::Result<()>,
) -> Option<print_input::SessionResponse> {
    (request["subtype"] == background_sessions::RENAME_SESSION).then(|| {
        let result = request["name"]
            .as_str()
            .ok_or_else(|| io::Error::other("Expected a session name."))
            .and_then(normalize_session_name)
            .and_then(|name| write(&name));
        print_input::SessionResponse::Ack(result.map_err(|error| error.to_string()))
    })
}

pub(crate) fn background_name_recorder<'a>(
    journal: &noa_code_agent::SessionJournal,
    input: Option<&'a Path>,
) -> impl Fn(&str) -> io::Result<()> + use<'a> {
    let record = journal.name_recorder();
    move |name| match &record {
        Some(record) => record(name),
        None => background_sessions::save_provisional_name(input.expect("background input"), name),
    }
}
