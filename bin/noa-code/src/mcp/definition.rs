use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde_json::Value;

use super::connector::{remote_kind, stdio_config};
use super::expansion::{expand_environment, withheld_from_remote_servers};
use super::server_settings::ServerSettings;
use super::{policy, sdk};

pub(super) struct Definition {
    pub(super) value: Value,
    pub(super) source: &'static str,
    pub(super) managed: bool,
    pub(super) sdk_tools: Option<sdk::ToolPolicies>,
    pub(super) plugin: Option<PluginServer>,
    pub(super) startup_plugin: bool,
    pub(super) declaration: Declaration,
    pub(super) scope_conflict: Option<String>,
}

#[derive(PartialEq)]
enum ConfiguredEndpoint<'a> {
    Remote(&'a str),
    Stdio(&'a str, &'a [Value]),
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ConnectionEndpoint {
    Remote(String, String, Option<String>),
    Stdio(Vec<String>),
}

#[derive(PartialEq, Eq)]
pub(super) enum Declaration {
    Default,
    Directory(PathBuf),
    InlineAgent,
}

#[derive(PartialEq, Eq)]
pub(super) struct PluginServer {
    pub(super) id: Option<String>,
    pub(super) official_channel_source: bool,
    pub(super) label: String,
    pub(super) root: PathBuf,
    pub(super) project: PathBuf,
    pub(super) project_adopted: bool,
    pub(super) isolate_provider_environment: bool,
    pub(super) user_config: BTreeMap<String, String>,
}

impl Definition {
    pub(super) fn new(value: Value, source: &'static str, managed: bool) -> Result<Self, String> {
        let sdk_tools = (source == "dynamic" && value["type"] == "sdk")
            .then(|| sdk::ToolPolicies::parse(&value))
            .transpose()?;
        Ok(Self {
            value,
            source,
            managed: managed || sdk_tools.is_some(),
            sdk_tools,
            plugin: None,
            startup_plugin: false,
            declaration: Declaration::Default,
            scope_conflict: None,
        })
    }

    pub(super) fn url_placeholder(&self) -> bool {
        matches!(remote_kind(&self.value), Ok(Some(_)))
            && self.value["url"]
                .as_str()
                .is_some_and(|url| url.trim().is_empty())
    }

    fn configured_endpoint(&self) -> Option<ConfiguredEndpoint<'_>> {
        if remote_kind(&self.value).ok()?.is_some() {
            let url = self.value["url"].as_str()?;
            return (!url.trim().is_empty()).then_some(ConfiguredEndpoint::Remote(url));
        }
        let command = self.value["command"].as_str()?;
        if command.trim().is_empty() {
            return None;
        }
        let args = match self.value.get("args") {
            Some(value) => value.as_array()?.as_slice(),
            None => &[],
        };
        Some(ConfiguredEndpoint::Stdio(command, args))
    }

    pub(super) fn connection_endpoint(&self) -> Option<ConnectionEndpoint> {
        if let Some(kind) = remote_kind(&self.value).ok()? {
            let url = self.expand(self.value["url"].as_str()?, true).ok()?;
            let url = kind.endpoint(&url).ok()?;
            return Some(ConnectionEndpoint::Remote(
                url.origin().ascii_serialization(),
                url.path().trim_end_matches('/').to_owned(),
                url.query().map(str::to_owned),
            ));
        }
        let config = stdio_config(&self.value).ok()?;
        let argv = std::iter::once(&config.command)
            .chain(&config.args)
            .map(|part| self.expand(part, false).ok())
            .collect::<Option<Vec<_>>>()?;
        Some(ConnectionEndpoint::Stdio(argv))
    }

    pub(super) fn describe_scope_conflict(
        &self,
        shadowed: &BTreeMap<&'static str, Definition>,
    ) -> Option<String> {
        let active = self.configured_endpoint()?;
        let mut differs = false;
        let mut scopes = Vec::new();
        for scope in ["user", "project", "local"] {
            if scope == self.source {
                scopes.push(scope);
            } else if let Some(endpoint) = shadowed.get(scope).and_then(Self::configured_endpoint) {
                scopes.push(scope);
                differs |= endpoint != active;
            }
        }
        differs.then(|| {
            format!(
                "Different endpoints are configured in these scopes: {}. Using the {} configuration.",
                scopes.join(", "),
                self.source
            )
        })
    }

    pub(super) fn sdk(&self) -> bool {
        self.sdk_tools.is_some()
    }

    pub(super) fn project_block(
        &self,
        name: &str,
        settings: &ServerSettings,
        saved: Option<bool>,
    ) -> Option<ProjectBlock> {
        if self.source != "project"
            && !self
                .plugin
                .as_ref()
                .is_some_and(|plugin| plugin.project_adopted)
        {
            return None;
        }
        let label = self.label(name);
        let choices = &settings.choices;
        if choices.denied.contains(name) || choices.denied.contains(label) {
            Some(ProjectBlock::Settings)
        } else if saved == Some(false) {
            Some(ProjectBlock::Rejected)
        } else if saved == Some(true)
            || choices.choice(name) == Some(true)
            || choices.choice(label) == Some(true)
        {
            None
        } else {
            Some(ProjectBlock::Approval)
        }
    }

    pub(super) fn label<'a>(&'a self, name: &'a str) -> &'a str {
        self.plugin
            .as_ref()
            .map_or(name, |plugin| plugin.label.as_str())
    }

    pub(super) fn admitted_by(&self, name: &str, rules: &policy::Rules) -> bool {
        rules.allows_with(name, self.label(name), &self.value, |text, remote| {
            self.expand(text, remote)
        })
    }

    pub(super) fn expand(&self, text: &str, remote: bool) -> Result<String, String> {
        self.expand_with(text, remote, false)
    }

    pub(super) fn expand_with(
        &self,
        text: &str,
        remote: bool,
        redact: bool,
    ) -> Result<String, String> {
        self.expand_tracking_missing(text, remote, redact, |_| Ok(()))
    }

    fn expand_tracking_missing(
        &self,
        text: &str,
        remote: bool,
        redact: bool,
        missing: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<String, String> {
        expand_environment(
            text,
            |variable| {
                remote && withheld_from_remote_servers(variable)
                    || self.isolates_provider_environment()
                        && crate::plugins::eval::MODEL_AUTH_ENV.contains(&variable)
            },
            redact,
            |variable| {
                let plugin = self.plugin.as_ref()?;
                if let Some(key) = variable.strip_prefix("user_config.") {
                    return plugin.user_config.get(key).cloned();
                }
                let path = match variable {
                    "CLAUDE_PLUGIN_ROOT" => &plugin.root,
                    "CLAUDE_PROJECT_DIR" => &plugin.project,
                    _ => return None,
                };
                Some(path.to_string_lossy().into_owned())
            },
            missing,
        )
    }

    pub(super) fn isolates_provider_environment(&self) -> bool {
        self.plugin
            .as_ref()
            .is_some_and(|plugin| plugin.isolate_provider_environment)
    }

    pub(super) fn config_warnings(&self) -> Vec<String> {
        let mut whitespace = BTreeSet::new();
        let mut missing = BTreeSet::new();
        let mut inspect = |field: String, raw: &str, remote: bool, key_whitespace: bool| {
            if key_whitespace || raw.trim() != raw {
                whitespace.insert(field);
            }
            let _ = self.expand_tracking_missing(raw, remote, true, |variable| {
                missing.insert(variable.to_owned());
                Ok(())
            });
        };
        for (field, remote) in [("command", false), ("url", true)] {
            if let Some(raw) = self.value[field].as_str() {
                inspect(field.to_owned(), raw, remote, false);
            }
        }
        if let Some(args) = self.value["args"].as_array() {
            for (index, arg) in args.iter().enumerate() {
                if let Some(raw) = arg.as_str() {
                    inspect(format!("args[{index}]"), raw, false, false);
                }
            }
        }
        for (field, remote) in [("env", false), ("headers", true)] {
            if let Some(values) = self.value[field].as_object() {
                for (key, value) in values {
                    let Some(raw) = value.as_str() else { continue };
                    let name = key.trim();
                    let path = if !name.is_empty()
                        && name
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(&byte))
                    {
                        format!("{field}.{name}")
                    } else {
                        format!("{field} key")
                    };
                    inspect(path, raw, remote, name != key);
                }
            }
        }
        let mut warnings = Vec::new();
        if !whitespace.is_empty() {
            let fields = whitespace.into_iter().collect::<Vec<_>>().join(", ");
            warnings.push(format!("Leading or trailing whitespace in: {fields}"));
        }
        if !missing.is_empty() {
            let variables = missing.into_iter().collect::<Vec<_>>().join(", ");
            warnings.push(format!("Missing environment variables: {variables}"));
        }
        warnings.extend(self.scope_conflict.iter().cloned());
        warnings
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ProjectBlock {
    Settings,
    Rejected,
    Approval,
}

impl ProjectBlock {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Settings => "Disabled in settings",
            Self::Rejected => "Project approval rejected",
            Self::Approval => "Project approval required",
        }
    }
}

pub(super) fn take_plugin_definitions(
    definitions: &mut BTreeMap<String, Definition>,
    order: Vec<String>,
) -> Vec<(String, Definition)> {
    order
        .into_iter()
        .filter_map(|name| {
            definitions
                .remove(&name)
                .map(|definition| (name, definition))
        })
        .collect()
}
