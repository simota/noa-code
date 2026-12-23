use std::path::Path;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::remote::RemoteHandler;
use super::{ConfiguredHook, HookRuntime};

#[derive(Clone)]
pub(crate) struct HookDescription {
    pub(crate) event: String,
    pub(crate) matcher: String,
    pub(crate) source: Arc<str>,
    pub(crate) location: Option<Arc<Path>>,
    pub(crate) hook: ConfiguredHook,
    fields: Map<String, Value>,
}

impl HookDescription {
    pub(crate) fn collect(
        hooks: &Map<String, Value>,
        event: &str,
        source: (Arc<str>, Option<Arc<Path>>),
        runtime: &HookRuntime,
        managed: bool,
        tool_conditions: bool,
        honor_once: bool,
    ) -> impl Iterator<Item = Self> {
        hooks
            .get(event)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(move |group| {
                group["hooks"].as_array().into_iter().flatten().filter_map({
                    let source = source.clone();
                    move |value| {
                        let hook = ConfiguredHook::from_config(
                            value,
                            event,
                            runtime,
                            managed,
                            tool_conditions,
                            honor_once,
                        )?;
                        let fields = Self::display_fields(&hook, value);
                        Some(Self {
                            event: event.to_owned(),
                            matcher: group["matcher"].as_str().unwrap_or_default().to_owned(),
                            source: source.0.clone(),
                            location: source.1.clone(),
                            hook,
                            fields,
                        })
                    }
                })
            })
    }

    fn display_fields(hook: &ConfiguredHook, value: &Value) -> Map<String, Value> {
        let mut fields: Map<String, Value> = [
            "command",
            "args",
            "shell",
            "prompt",
            "server",
            "tool",
            "if",
            "async",
            "asyncRewake",
            "timeout",
            "onFailure",
        ]
        .into_iter()
        .filter_map(|key| Some((key.into(), value.get(key)?.clone())))
        .collect();
        if hook.once().is_some() {
            fields.insert("once".into(), Value::Bool(true));
        }
        if let ConfiguredHook::Remote(hook) = hook
            && let RemoteHandler::Http(hook) = &hook.handler
        {
            let mut url = hook.definition.url.clone();
            url.set_query(None);
            fields.insert("url".into(), json!(url.as_str()));
        }
        fields
    }

    pub(crate) fn kind(&self) -> &str {
        self.hook.kind()
    }

    pub(crate) fn completed(&self) -> bool {
        self.hook.completed()
    }

    pub(crate) fn rearm(&self) {
        if let Some(once) = self.hook.once() {
            once.reset();
        }
    }

    pub(crate) fn details(&self) -> String {
        let location = self
            .location
            .as_ref()
            .map_or_else(String::new, |path| format!("\n{}", path.display()));
        let fields = serde_json::to_string_pretty(&self.fields).expect("hook description");
        let matcher = if self.matcher.is_empty() {
            "(any)"
        } else {
            &self.matcher
        };
        let state = if self.hook.enabled() {
            "Available"
        } else {
            "Unavailable"
        };
        format!(
            "{} · {}\n{}{}\nMatcher {matcher} · {state}\n{fields}",
            self.event,
            self.kind(),
            self.source,
            location,
        )
    }
}
