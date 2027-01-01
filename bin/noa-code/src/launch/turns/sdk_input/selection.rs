use std::io;
use std::path::Path;

use noa_code_agent::{Agent, SessionConfig, SessionJournal};
use noa_code_core::Message;
use serde_json::Value;

use crate::model_controls::{Controls, ModelPickerRequest, SelectionSnapshot};
use crate::print_input::{self, SessionResponse};
use crate::providers::{Api, Backend};
use crate::runtime::{Runtime, Terminal};
use crate::session_status::attached_session_status;
use crate::{background_sessions, context_view, peer_messaging, settings};

pub(super) struct IdleRequests<'a, 'b> {
    pub(super) agent: &'a Agent,
    pub(super) api: &'a Api,
    pub(super) background_input: Option<&'a Path>,
    pub(super) history: &'a [Message],
    pub(super) journal: &'a SessionJournal,
    pub(super) model_controls: &'a Controls<'b>,
    pub(super) peers: Option<&'a peer_messaging::Session>,
    pub(super) provider: Backend,
    pub(super) slash_commands: bool,
    pub(super) terminal: &'a Terminal,
}

pub(super) struct Answer {
    pub(super) response: SessionResponse,
    pub(super) selection_accepted: bool,
}

impl From<SessionResponse> for Answer {
    fn from(response: SessionResponse) -> Self {
        Self {
            response,
            selection_accepted: false,
        }
    }
}

impl IdleRequests<'_, '_> {
    pub(super) async fn answer(
        &self,
        request: &Value,
        (model, effort): (&mut String, &mut String),
        record: impl FnOnce(&str, &str) -> io::Result<()>,
    ) -> Answer {
        let Self {
            api,
            model_controls,
            provider,
            ..
        } = *self;
        if self.slash_commands && request["subtype"] == background_sessions::MODEL_PICKER {
            let choice = match ModelPickerRequest::parse(request) {
                Ok(request) => {
                    model_controls
                        .attached_picker(request, (provider, model, effort), record)
                        .await
                }
                Err(error) => Err(error),
            };
            return Answer {
                selection_accepted: choice.is_ok(),
                response: SessionResponse::ModelPicker(choice),
            };
        }
        if self.slash_commands
            && let Some(response) = attached_session_status(
                request,
                (provider, model),
                model_controls,
                Some(api),
                self.background_input,
                self.peers,
            )
        {
            return response.into();
        }
        if print_input::settings_request_needs_model(request) {
            return SessionResponse::AppliedModel(Some(
                model_controls.sdk_applied_model(provider, model, effort),
            ))
            .into();
        }
        if request["subtype"] == "set_max_thinking_tokens" {
            let result = model_controls.select_sdk_thinking(request);
            return Answer {
                selection_accepted: result == Ok(true),
                response: SessionResponse::Ack(result.map(|_| ())),
            };
        }
        if request["subtype"] == "get_context_usage" {
            return context_view::Snapshot::from_history(
                &self.agent.system_prompt(),
                context_view::available_specs(&self.agent.tools)
                    .chain(context_view::available_specs(&self.terminal.mcp_tools())),
                self.history,
                self.journal.context(),
            )
            .query(
                request,
                model_controls.context_window(provider, model),
                (provider, Some(api), model_controls.thinking()),
            )
            .into();
        }
        let result = model_controls
            .select_sdk_model((provider, model, effort), request, Some(api), record)
            .await;
        Answer {
            selection_accepted: result.is_ok(),
            response: SessionResponse::Model(result),
        }
    }
}

pub(super) fn apply_changed_selection(
    before: &SelectionSnapshot,
    (provider, api): (Backend, &Api),
    model_controls: &Controls<'_>,
    runtime: &mut Runtime,
    config: &SessionConfig,
    settings: &settings::Settings,
    terminal: &mut Terminal,
) {
    if model_controls.selection_changed(provider, before, config) {
        model_controls.use_session_model((provider, api), runtime, config);
        terminal
            .structured_output
            .as_mut()
            .expect("stream output")
            .set_model(&settings.request_model(provider, &config.model, false));
    }
}
