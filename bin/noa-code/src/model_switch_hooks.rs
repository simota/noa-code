use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noa_code_anthropic::{CacheTtl, strip_extended_context_suffix};
use noa_code_core::TokenUsage;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::configured_hooks::ConfiguredHook;
use crate::model_controls::{ModelCache, picker_model_name};
use crate::providers::Backend;
use crate::settings::{DirectorySettings, Settings, context_model_release};
use crate::usage_view::Spend;

pub(crate) const PRE_MODEL_SWITCH: &str = "PreModelSwitch";
pub(crate) const POST_MODEL_SWITCH: &str = "PostModelSwitch";
pub(crate) const POST_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Command,
    Picker,
    Sdk,
    Auto,
    Resume,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Picker => "picker",
            Self::Sdk => "sdk",
            Self::Auto => "auto",
            Self::Resume => "resume",
        }
    }
}

#[derive(Clone)]
pub(crate) struct ModelSwitchHooks {
    pub directories: DirectorySettings,
    cwd: PathBuf,
    spend: Spend,
    pub cache: ModelCache,
    usage: Arc<Mutex<Option<TokenUsage>>>,
    selection: Arc<Mutex<Option<(Backend, String)>>>,
}

#[derive(Clone, Default)]
pub(crate) struct PostSwitchOutput {
    pub messages: Vec<String>,
    pub context: Vec<String>,
}

struct Switch {
    cwd: PathBuf,
    canonical: Option<&'static str>,
    input: Value,
    after_session_start: Option<tokio::sync::oneshot::Receiver<()>>,
}

#[derive(Default)]
pub(crate) struct PreparedSwitch {
    switch: Option<Switch>,
    messages: Vec<String>,
    pub permits_warm_switch: bool,
    pub wait_for_sdk_post: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Decision {
    Continue,
    Allow,
    Ask,
    Deny,
}

impl ModelSwitchHooks {
    pub(crate) fn new(
        directories: DirectorySettings,
        cwd: PathBuf,
        spend: Spend,
        usage: Option<TokenUsage>,
    ) -> Self {
        Self {
            directories,
            cwd,
            spend,
            cache: ModelCache::default(),
            usage: Arc::new(Mutex::new(usage)),
            selection: Arc::default(),
        }
    }

    pub(crate) fn record_usage(&self, usage: Option<TokenUsage>) {
        *self.usage.lock().expect("model switch usage") = usage;
    }

    pub(crate) fn select(&self, backend: Backend, model: &str) {
        let mut selection = self.selection.lock().expect("model switch selection");
        if !selection
            .as_ref()
            .is_some_and(|(current_backend, current)| {
                *current_backend == backend && current == model
            })
        {
            *selection = Some((backend, model.to_owned()));
        }
    }

    pub(crate) fn planning_changed(&self, settings: &Settings, was_planning: bool) {
        let planning = settings.permissions.planning();
        if was_planning == planning
            || !self.directories.has_turn_hooks(POST_MODEL_SWITCH)
                && self.directories.sdk_model_switch().is_none()
        {
            return;
        }
        let selection = self
            .selection
            .lock()
            .expect("model switch selection")
            .clone();
        if let Some((backend, model)) = selection {
            let from = effective_model(settings, backend, &model, was_planning);
            let to = effective_model(settings, backend, &model, planning);
            if let Some(switch) = self.switch(settings, backend, (&from, &to), (Source::Auto, None))
            {
                self.dispatch_post(switch, None);
            }
        }
    }

    pub(crate) fn resumed(
        &self,
        settings: &Settings,
        backend: Backend,
        from: &str,
        restored: &str,
        after_session_start: Option<tokio::sync::oneshot::Receiver<()>>,
    ) {
        let to = effective_model(settings, backend, restored, settings.permissions.planning());
        if let Some(mut switch) = self.switch(
            settings,
            backend,
            (from, &to),
            (Source::Resume, Some(restored)),
        ) {
            switch.after_session_start = after_session_start;
            self.dispatch_post(switch, None);
        }
    }

    fn switch(
        &self,
        settings: &Settings,
        backend: Backend,
        (from, to): (&str, &str),
        (source, requested): (Source, Option<&str>),
    ) -> Option<Switch> {
        if from == to {
            return None;
        }
        let canonical = context_model_release(settings.model_behavior_reference(to));
        let cwd = self
            .directories
            .shell_directory()
            .unwrap_or_else(|| self.cwd.clone());
        let tokens = self
            .usage
            .lock()
            .expect("model switch usage")
            .as_ref()
            .map_or(0, |usage| {
                usage
                    .input_tokens
                    .unwrap_or_default()
                    .saturating_add(usage.output_tokens.unwrap_or_default())
            });
        let ttl = settings.prompt_cache_ttl();
        let one_hour = ttl == CacheTtl::OneHour;
        let (cost, pricing) =
            self.spend
                .pricing()
                .model_switch_cache_write(backend.name(), to, tokens, one_hour);
        let mut input = self.directories.model_switch_input(&cwd);
        input["permission_mode"] = json!(
            settings
                .permissions
                .active_mode()
                .map_or("default", |mode| mode.name())
        );
        input["from_model"] = json!(from);
        input["to_model"] = json!(to);
        input["requested_model"] = json!(requested);
        input["source"] = json!(source.name());
        input["context_tokens"] = json!(tokens);
        input["prompt_cache_warm"] = json!(self.cache.loses_warm_prefix(to, ttl));
        input["cache_ttl"] = json!(if one_hour { "1h" } else { "5m" });
        input["estimated_cache_write_usd"] = json!(cost);
        input["pricing"] = json!(pricing);
        Some(Switch {
            cwd,
            canonical,
            input,
            after_session_start: None,
        })
    }

    pub(crate) fn before<'a>(
        &'a self,
        settings: &'a Settings,
        (backend, from, to): (Backend, &'a str, &'a str),
        (source, requested, interactive): (Source, Option<&'a str>, bool),
    ) -> futures_util::future::LocalBoxFuture<'a, Result<PreparedSwitch, String>> {
        Box::pin(async move {
            let sdk = self.directories.sdk_model_switch();
            if !self.directories.has_turn_hooks(PRE_MODEL_SWITCH)
                && !self.directories.has_turn_hooks(POST_MODEL_SWITCH)
                && sdk.is_none()
            {
                return Ok(PreparedSwitch::default());
            }
            let planning = settings.permissions.planning();
            let label = picker_model_name(to);
            let from = effective_model(settings, backend, from, planning);
            let to = effective_model(settings, backend, to, planning);
            let requested = requested.filter(|name| !name.eq_ignore_ascii_case("default"));
            let Some(mut switch) =
                self.switch(settings, backend, (&from, &to), (source, requested))
            else {
                return Ok(PreparedSwitch::default());
            };
            switch.input["hook_event_name"] = json!(PRE_MODEL_SWITCH);
            if source == Source::Command
                && sdk.is_some()
                && switch.input["prompt_id"].is_null()
                && let Ok(prompt_id) = crate::managed_sessions::random_session_id()
            {
                switch.input["prompt_id"] = json!(prompt_id);
            }

            let mut feedback = PreparedSwitch::default();
            let mut decision = Decision::Continue;
            let mut reason = String::new();
            let configured = run(
                self.directories
                    .model_switch_hooks(PRE_MODEL_SWITCH, switch.canonical),
                &switch.cwd,
                PRE_MODEL_SWITCH,
                &switch.input,
            );
            let callbacks = async {
                match sdk {
                    Some(sdk) => {
                        sdk.run(switch.canonical, PRE_MODEL_SWITCH, &switch.input, None)
                            .await
                    }
                    None => Vec::new(),
                }
            };
            let (configured, callbacks) = tokio::join!(configured, callbacks);
            for result in configured.into_iter().chain(callbacks) {
                let (answer, detail) = match result {
                    Ok(value) => {
                        collect(&value, "systemMessage", &mut feedback.messages);
                        let specific = &value["hookSpecificOutput"];
                        let answer = if value["decision"] == "block" {
                            Decision::Deny
                        } else {
                            match specific["permissionDecision"].as_str() {
                                Some("deny") => Decision::Deny,
                                Some("ask") => Decision::Ask,
                                Some("allow") => Decision::Allow,
                                _ => Decision::Continue,
                            }
                        };
                        let detail = value["reason"]
                            .as_str()
                            .or_else(|| specific["permissionDecisionReason"].as_str());
                        (
                            answer,
                            detail
                                .filter(|detail| !detail.trim().is_empty())
                                .unwrap_or("Model switch declined")
                                .to_owned(),
                        )
                    }
                    Err(error) => (Decision::Deny, error),
                };
                if answer > decision {
                    decision = answer;
                    reason = crate::tui::safe_text(&detail);
                }
            }
            let can_ask = interactive && crate::tui::available();
            if decision == Decision::Ask && can_ask {
                let approved = crate::tui::select_menu_item(
                    &reason,
                    &[("Keep current model", false), ("Switch model", false)],
                    false,
                )
                .map_err(|error| error.to_string())?
                .is_some_and(|(index, _)| index == 1);
                if !approved {
                    return Err(feedback.report("Model unchanged.".into()));
                }
            } else if decision >= Decision::Ask {
                if decision == Decision::Ask && source != Source::Sdk {
                    reason.push_str(" (run /model interactively to confirm)");
                }
                let message = if source == Source::Sdk {
                    format!("Model switch blocked by a PreModelSwitch hook: {reason}")
                } else {
                    format!(
                        "Model switch to {label} was blocked by a PreModelSwitch hook: {reason}"
                    )
                };
                return Err(feedback.report(message));
            }
            feedback.permits_warm_switch = matches!(decision, Decision::Allow | Decision::Ask);
            feedback.switch = Some(switch);
            Ok(feedback)
        })
    }

    pub(crate) fn after(&self, prepared: &mut PreparedSwitch) -> Option<oneshot::Receiver<()>> {
        let switch = prepared.switch.take()?;
        let (notify, dispatched) = if prepared.wait_for_sdk_post {
            let (notify, dispatched) = oneshot::channel();
            (Some(notify), Some(dispatched))
        } else {
            (None, None)
        };
        self.dispatch_post(switch, notify);
        dispatched
    }

    fn dispatch_post(&self, mut switch: Switch, dispatched: Option<oneshot::Sender<()>>) {
        let hooks: Vec<_> = self
            .directories
            .model_switch_hooks(POST_MODEL_SWITCH, switch.canonical)
            .collect();
        let sdk = self
            .directories
            .sdk_model_switch()
            .filter(|sdk| sdk.has_after(switch.canonical));
        if hooks.is_empty() && sdk.is_none() {
            self.directories.set_post_model_switch(None);
            return;
        }
        let dispatched = dispatched.filter(|_| sdk.is_some());
        switch.input["hook_event_name"] = json!(POST_MODEL_SWITCH);
        let (send, output) = tokio::sync::watch::channel(None);
        self.directories.set_post_model_switch(Some(output));
        tokio::spawn(async move {
            if let Some(started) = switch.after_session_start
                && started.await.is_err()
            {
                return;
            }
            let mut output = PostSwitchOutput::default();
            let configured = run(
                hooks.into_iter(),
                &switch.cwd,
                POST_MODEL_SWITCH,
                &switch.input,
            );
            let callbacks = async {
                match sdk {
                    Some(sdk) => {
                        sdk.run(
                            switch.canonical,
                            POST_MODEL_SWITCH,
                            &switch.input,
                            dispatched,
                        )
                        .await
                    }
                    None => Vec::new(),
                }
            };
            let (configured, callbacks) = tokio::join!(configured, callbacks);
            for answer in configured.into_iter().chain(callbacks).flatten() {
                collect(&answer, "systemMessage", &mut output.messages);
                let context = answer["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .or_else(|| answer["additionalContext"].as_str());
                if let Some(context) = context.filter(|text| !text.trim().is_empty()) {
                    output.context.push(crate::sdk_hooks::hook_context(
                        "PostModelSwitch hook context",
                        context,
                    ));
                }
            }
            send.send_replace(Some(output));
        });
    }
}

pub(crate) fn effective_model(
    settings: &Settings,
    backend: Backend,
    selected: &str,
    planning: bool,
) -> String {
    let model = settings.request_model(backend, selected, planning);
    let base = strip_extended_context_suffix(&model).unwrap_or(&model);
    if backend == Backend::Anthropic
        && let Some(mapped) = settings.model_overrides().get(base)
    {
        mapped.clone()
    } else {
        model.into_owned()
    }
}

async fn run(
    hooks: impl Iterator<Item = ConfiguredHook>,
    cwd: &std::path::Path,
    event: &'static str,
    input: &Value,
) -> Vec<Result<Value, String>> {
    let input = input.to_string();
    futures_util::future::join_all(hooks.map(|hook| {
        let input = input.as_bytes();
        async move {
            match hook
                .command_event(cwd, input, event, Value::is_object)
                .await
            {
                Err(error)
                    if !hook.blocks_on_failure()
                        && error.kind() != std::io::ErrorKind::TimedOut =>
                {
                    Ok(Value::Null)
                }
                result => result.map_err(|error| error.to_string()),
            }
        }
    }))
    .await
}

fn collect(answer: &Value, key: &str, output: &mut Vec<String>) {
    if let Some(message) = answer[key].as_str().filter(|text| !text.trim().is_empty()) {
        output.push(crate::tui::safe_text(message));
    }
}

impl PreparedSwitch {
    pub(crate) fn report(self, mut message: String) -> String {
        for note in self.messages {
            message.push('\n');
            message.push_str(&note);
        }
        message
    }

    pub(crate) fn into_messages(self) -> Vec<String> {
        self.messages
    }
}
