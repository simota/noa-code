use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::managed_sessions;
use crate::mcp::sdk::Host;
use crate::model_switch_hooks::PostSwitchOutput;
use crate::sdk_hooks::Hooks;

use super::DirectorySettings;
use super::session_hooks::ActiveHookPrompt;

impl DirectorySettings {
    pub(crate) fn set_sdk_model_switch(
        &self,
        hooks: Option<crate::sdk_hooks::ModelSwitchCallbacks>,
    ) {
        *self
            .sdk_model_switch
            .lock()
            .expect("SDK model switch hooks") = hooks;
    }

    pub(crate) fn sdk_model_switch(&self) -> Option<crate::sdk_hooks::ModelSwitchCallbacks> {
        if self.hooks_disabled() {
            return None;
        }
        self.sdk_model_switch
            .lock()
            .expect("SDK model switch hooks")
            .clone()
    }

    pub(crate) fn set_post_model_switch(
        &self,
        pending: Option<tokio::sync::watch::Receiver<Option<PostSwitchOutput>>>,
    ) {
        self.current.lock().expect("hook session").post_model_switch = pending;
    }

    pub(crate) fn model_switch_input(&self, cwd: &Path) -> Value {
        let session = self.current.lock().expect("hook session");
        let mut input = session.hook_input(cwd);
        if let Some(prompt_id) = &session.hook_prompt_id {
            input["prompt_id"] = json!(prompt_id);
        }
        input
    }

    pub(crate) fn begin_hook_prompt(&self, id: &str, user_prompt: bool) -> ActiveHookPrompt {
        {
            let mut session = self.current.lock().expect("hook session");
            session.hook_prompt_id = Some(id.to_owned());
            session.last_hook_prompt_id = Some(id.to_owned());
            if user_prompt {
                session.last_user_prompt_id = Some(id.to_owned());
            }
        }
        ActiveHookPrompt {
            session: self.current.clone(),
            id: id.to_owned(),
        }
    }

    pub(crate) fn set_sdk_config_change(
        &self,
        hooks: &Hooks,
        host: &Host,
        context: &noa_code_tools::ContextFiles,
    ) {
        if !self.hooks_disabled() && hooks.has_skill_config_change() {
            context.protect_skill_reloads();
        }
        self.config_files.set_sdk(
            hooks
                .has_config_change()
                .then(|| (hooks.clone(), host.clone())),
        );
    }

    pub(in crate::settings) fn config_change_input(&self, cwd: &Path) -> Option<Value> {
        let mut session = self.current.lock().expect("hook session");
        if session.id.is_empty() {
            return None;
        }
        let mut input = session.hook_input(cwd);
        if session.transcript.is_none() {
            input["transcript_path"] = json!(crate::sdk_transcript_path(&session.id, None));
        }
        if session.last_hook_prompt_id.is_none() {
            session.last_hook_prompt_id = managed_sessions::random_session_id().ok();
        }
        if let Some(id) = &session.last_hook_prompt_id {
            input["prompt_id"] = json!(id);
        }
        Some(input)
    }

    pub(crate) fn hook_prompt_id(&self) -> Option<String> {
        self.current
            .lock()
            .expect("hook session")
            .hook_prompt_id
            .clone()
    }

    pub(crate) fn last_user_prompt_id(&self) -> Option<String> {
        self.current
            .lock()
            .expect("hook session")
            .last_user_prompt_id
            .clone()
    }

    pub(crate) async fn take_post_model_switch(&self, wait: Duration) -> Option<PostSwitchOutput> {
        let (generation, mut pending) = {
            let state = self.current.lock().expect("hook session");
            (state.generation, state.post_model_switch.clone()?)
        };
        let finished = tokio::time::timeout(wait, pending.wait_for(Option::is_some))
            .await
            .is_ok();
        let mut state = self.current.lock().expect("hook session");
        if state.generation != generation {
            return None;
        }
        let latest = state.post_model_switch.as_ref()?;
        let output = latest.borrow().clone();
        if output.is_some() || finished && latest.same_channel(&pending) {
            state.post_model_switch = None;
        }
        output
    }

    pub(crate) fn note_model_switch_messages(&self, messages: Vec<String>) {
        let mut state = self.current.lock().expect("hook session");
        state.model_switch_messages.extend(messages);
    }

    pub(crate) fn take_model_switch_messages(&self) -> Vec<String> {
        let mut state = self.current.lock().expect("hook session");
        std::mem::take(&mut state.model_switch_messages)
    }
}
