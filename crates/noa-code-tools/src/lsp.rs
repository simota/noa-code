use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerConfig {
    pub command: String,
    pub extension_to_language: BTreeMap<String, String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub initialization_options: Value,
    #[serde(default)]
    pub settings: Value,
    pub transport: Option<String>,
    pub workspace_folder: Option<String>,
    pub startup_timeout: Option<u64>,
    pub shutdown_timeout: Option<u64>,
    pub request_timeout: Option<u64>,
    pub restart_on_crash: Option<bool>,
    pub max_restarts: Option<u32>,
    pub diagnostics: Option<bool>,
    #[serde(skip)]
    user_config: BTreeMap<String, String>,
}

impl ServerConfig {
    pub fn parse(value: &Value) -> Result<Self, String> {
        let config: Self = serde_json::from_value(value.clone())
            .map_err(|_| "Invalid language server configuration")?;
        if config
            .transport
            .as_deref()
            .is_some_and(|kind| !matches!(kind, "stdio" | "socket"))
        {
            return Err("Language server transport must be stdio or socket".into());
        }
        if config.extension_to_language.is_empty()
            || config
                .extension_to_language
                .iter()
                .any(|(extension, language)| {
                    !extension.starts_with('.')
                        || extension.len() < 2
                        || extension.contains(['/', '\\'])
                        || language.trim().is_empty()
                        || language.chars().any(char::is_control)
                })
        {
            return Err(
                "Language server requires extensionToLanguage mappings such as .rs to rust".into(),
            );
        }
        if [
            config.startup_timeout,
            config.request_timeout,
            config.shutdown_timeout,
        ]
        .contains(&Some(0))
        {
            return Err("Language server timeouts must be positive".into());
        }
        Ok(config)
    }

    pub fn for_project(&self, root: &Path, project: &Path) -> Result<Self, String> {
        let mut config = self.clone();
        let expand = |value: &str| self.expand(value, root, project);
        config.command = expand(&config.command)?;
        if config.command.trim().is_empty()
            || config.command.chars().any(char::is_control)
            || !Path::new(&config.command).is_absolute()
                && config.command.contains(char::is_whitespace)
        {
            return Err("Language server command must be an executable name or path".into());
        }
        for value in config
            .args
            .iter_mut()
            .chain(config.env.values_mut())
            .chain(&mut config.workspace_folder)
        {
            *value = expand(value)?;
        }
        expand_json(&mut config.settings, &expand)?;
        expand_json(&mut config.initialization_options, &expand)?;
        config.env.insert(
            "CLAUDE_PLUGIN_ROOT".into(),
            root.to_string_lossy().into_owned(),
        );
        config.env.insert(
            "CLAUDE_PROJECT_DIR".into(),
            project.to_string_lossy().into_owned(),
        );
        Ok(config)
    }

    pub fn with_user_config(mut self, options: BTreeMap<String, String>) -> Self {
        self.user_config = options;
        self
    }

    fn expand(&self, mut value: &str, root: &Path, project: &Path) -> Result<String, String> {
        let mut expanded = String::new();
        while let Some((prefix, tail)) = value.split_once("${") {
            let Some((variable, rest)) = tail.split_once('}') else {
                break;
            };
            expanded.push_str(prefix);
            match (variable, variable.strip_prefix("user_config.")) {
                ("CLAUDE_PLUGIN_ROOT", _) => expanded.push_str(&root.to_string_lossy()),
                ("CLAUDE_PROJECT_DIR", _) => expanded.push_str(&project.to_string_lossy()),
                (_, Some(key)) => {
                    let value = self
                        .user_config
                        .get(key)
                        .ok_or_else(|| format!("Language server plugin option {key:?} is unset"))?;
                    expanded.push_str(value);
                }
                _ => {
                    expanded.push_str("${");
                    expanded.push_str(variable);
                    expanded.push('}');
                }
            }
            value = rest;
        }
        expanded.push_str(value);
        Ok(expanded)
    }
}

fn expand_json(
    value: &mut Value,
    expand: &impl Fn(&str) -> Result<String, String>,
) -> Result<(), String> {
    match value {
        Value::String(text) => *text = expand(text)?,
        Value::Array(items) => {
            for item in items {
                expand_json(item, expand)?;
            }
        }
        Value::Object(fields) => {
            for field in fields.values_mut() {
                expand_json(field, expand)?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolInput {
    pub operation: String,
    pub file_path: PathBuf,
    pub line: Option<u32>,
    pub character: Option<u32>,
    pub query: Option<String>,
}

impl ToolInput {
    pub fn method(&self) -> &'static str {
        match self.operation.as_str() {
            "goToDefinition" => "textDocument/definition",
            "findReferences" => "textDocument/references",
            "hover" => "textDocument/hover",
            "documentSymbol" => "textDocument/documentSymbol",
            "workspaceSymbol" => "workspace/symbol",
            "goToImplementation" => "textDocument/implementation",
            "prepareCallHierarchy" | "incomingCalls" | "outgoingCalls" => {
                "textDocument/prepareCallHierarchy"
            }
            _ => unreachable!("validated LSP operation"),
        }
    }

    pub fn position(&self) -> Option<Value> {
        Some(json!({
            "line": self.line?.checked_sub(1)?,
            "character": self.character?.checked_sub(1)?,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_servers_expand_plugin_options_and_paths_in_one_pass() {
        let command = ServerConfig::parse(&json!({
            "command":"${CLAUDE_PLUGIN_ROOT}/server",
            "args":["${user_config.target}","${CLAUDE_PROJECT_DIR}"],
            "env":{"TARGET":"${user_config.target}"},
            "settings":{"nested":["${user_config.target}",false]},
            "initializationOptions":{"path":"${CLAUDE_PROJECT_DIR}/code"},
            "extensionToLanguage":{".rs":"rust"},
        }))
        .unwrap();
        let plugin = Path::new("/plugin");
        let checkout = Path::new("/project");
        assert!(
            command
                .for_project(plugin, checkout)
                .err()
                .unwrap()
                .contains("target")
        );
        let literal = "${CLAUDE_PROJECT_DIR}/option";
        let configured = command
            .with_user_config(BTreeMap::from([("target".into(), literal.into())]))
            .for_project(plugin, checkout)
            .unwrap();
        assert_eq!(configured.command, "/plugin/server");
        assert_eq!(configured.args, [literal, "/project"]);
        assert_eq!(configured.env["TARGET"], literal);
        assert_eq!(configured.settings["nested"], json!([literal, false]));
        assert_eq!(configured.initialization_options["path"], "/project/code");
    }
}
