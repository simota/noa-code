use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use noa_code_tools::ChildGroup;
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::{Declaration, Definition, RemoteKind, withheld_from_remote_servers};
use crate::settings;

const MAX_OUTPUT: u64 = 65_536;
const TIMEOUT: Duration = Duration::from_secs(10);

pub(super) fn command(value: &Value) -> Result<Option<&str>, &'static str> {
    value
        .get("headersHelper")
        .map(|helper| {
            helper
                .as_str()
                .filter(|command| !command.trim().is_empty())
                .ok_or("MCP headersHelper must be a nonempty command string")
        })
        .transpose()
}

pub(super) fn credential_variable(name: &str) -> bool {
    if name
        .strip_prefix("GIT_CONFIG_KEY_")
        .is_some_and(|index| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    withheld_from_remote_servers(&upper)
        || matches!(
            upper.as_str(),
            "IDENTITY_HEADER" | "AZURE_FEDERATED_TOKEN_FILE" | "AZURE_CLIENT_CERTIFICATE_PATH"
        )
        || ["TOKEN", "SECRET", "PASSWORD", "KEY", "AUTH", "CREDENTIAL"]
            .iter()
            .any(|word| upper.contains(word))
}

pub(super) struct Scope<'a> {
    pub(super) config_home: Option<&'a Path>,
    pub(super) trust_file: Option<&'a Path>,
    pub(super) warn_untrusted: bool,
}

pub(super) struct Helper {
    command: String,
    kind: RemoteKind,
    name: String,
    url: String,
    cwd: PathBuf,
    plugin_root: Option<PathBuf>,
    filter_environment: bool,
    isolate_provider_environment: bool,
    trust: Option<(PathBuf, Option<PathBuf>)>,
    warn_untrusted: bool,
    warned: AtomicBool,
}

impl Helper {
    pub(super) fn task_identity(&self) -> u64 {
        let mut identity = DefaultHasher::new();
        (
            &self.command,
            &self.name,
            &self.url,
            &self.cwd,
            &self.plugin_root,
            self.filter_environment,
            self.isolate_provider_environment,
            &self.trust,
        )
            .hash(&mut identity);
        identity.finish()
    }

    pub(super) fn configured(
        definition: &Definition,
        kind: RemoteKind,
        name: &str,
        raw_url: &str,
        cwd: &Path,
        scope: Scope<'_>,
    ) -> Result<Option<Arc<Self>>, String> {
        let Some(command) = command(&definition.value)? else {
            return Ok(None);
        };
        let plugin_root = definition.plugin.as_ref().map(|plugin| plugin.root.clone());
        if plugin_root.is_some() && command.contains("${user_config.") {
            return Err("MCP plugin headersHelper cannot reference user_config".into());
        }
        let configuration_dir = || {
            scope
                .config_home
                .map(Path::to_owned)
                .or_else(crate::claude_config_dir)
                .ok_or("Cannot locate the MCP configuration directory for headersHelper")
        };
        let mut trust_root = None;
        let mut filter_environment = plugin_root.is_some();
        let directory = match (&plugin_root, definition.source, &definition.declaration) {
            (Some(root), _, _) => root.clone(),
            (_, "project" | "local", Declaration::Directory(directory)) => {
                filter_environment = definition.source == "project";
                trust_root = Some(settings::workspace_permission_scope(directory).into_owned());
                directory.clone()
            }
            (_, "agent", Declaration::Directory(root)) => {
                filter_environment = true;
                trust_root = Some(root.clone());
                if root == settings::workspace_permission_scope(cwd).as_ref() {
                    cwd.to_owned()
                } else {
                    configuration_dir()?
                }
            }
            (_, "dynamic", _) | (_, "agent", Declaration::InlineAgent) => cwd.to_owned(),
            _ => configuration_dir()?,
        };
        Ok(Some(Arc::new(Self {
            command: command.to_owned(),
            kind,
            name: definition.label(name).to_owned(),
            url: definition.expand_with(raw_url, true, filter_environment)?,
            cwd: directory,
            plugin_root,
            filter_environment,
            isolate_provider_environment: definition.isolates_provider_environment(),
            trust: trust_root.map(|root| (root, scope.trust_file.map(Path::to_owned))),
            warn_untrusted: scope.warn_untrusted,
            warned: AtomicBool::new(false),
        })))
    }

    pub(super) async fn resolve(&self) -> io::Result<Option<HeaderMap>> {
        if let Some((root, file)) = &self.trust
            && (settings::is_home_workspace(root)
                || !settings::workspace_trust_roots(file.as_deref()).contains(root))
        {
            if self.warn_untrusted && !self.warned.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "noa-code: MCP {} headersHelper not run. Open {} interactively and accept workspace trust.",
                    self.name,
                    crate::tui::safe_text(&root.to_string_lossy())
                );
            }
            return Ok(None);
        }
        tokio::time::timeout(TIMEOUT, self.execute())
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "MCP headersHelper timed out"))?
            .map(Some)
    }

    async fn execute(&self) -> io::Result<HeaderMap> {
        let mut command = Command::new("/bin/sh");
        noa_code_core::withhold_provider_credentials(command.as_std_mut());
        command
            .args(["-c", &self.command])
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .env("CLAUDE_CODE_MCP_SERVER_NAME", &self.name)
            .env("CLAUDE_CODE_MCP_SERVER_URL", &self.url)
            .env_remove("MCP_CLIENT_SECRET")
            .env_remove("CLAUDE_PLUGIN_ROOT");
        if let Some(root) = &self.plugin_root {
            command.env("CLAUDE_PLUGIN_ROOT", root);
        }
        if self.filter_environment {
            for (name, _) in std::env::vars_os() {
                let key = name.to_string_lossy();
                if credential_variable(&key)
                    || self.isolate_provider_environment
                        && crate::plugins::eval::MODEL_AUTH_ENV.contains(&key.as_ref())
                {
                    command.env_remove(name);
                }
            }
        }
        let mut child = command
            .spawn()
            .map_err(|_| io::Error::other("Cannot start the MCP headersHelper command"))?;
        let _group = ChildGroup::for_child(&child);
        let mut output = Vec::new();
        child
            .stdout
            .take()
            .expect("piped headersHelper stdout")
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut output)
            .await
            .map_err(|_| io::Error::other("Cannot read the MCP headersHelper output"))?;
        if output.len() as u64 > MAX_OUTPUT {
            return Err(io::Error::other(
                "MCP headersHelper output exceeded the size limit",
            ));
        }
        if !child
            .wait()
            .await
            .map_err(|_| io::Error::other("Cannot wait for the MCP headersHelper command"))?
            .success()
        {
            return Err(io::Error::other("MCP headersHelper command failed"));
        }
        self.parse(&output)
    }

    fn parse(&self, output: &[u8]) -> io::Result<HeaderMap> {
        let pairs: BTreeMap<String, String> = serde_json::from_slice(output).map_err(|_| {
            io::Error::other("MCP headersHelper must output a JSON object of string headers")
        })?;
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            let name = self.kind.header_name(&name).map_err(io::Error::other)?;
            let mut value = HeaderValue::from_str(&value)
                .map_err(|_| io::Error::other("Invalid MCP headersHelper header value"))?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        Ok(headers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn project_headers_helper_requires_exact_trust_and_runs_from_the_declaration_directory() {
        let parent = noa_code_tools::tempdir().unwrap();
        let project = parent.path().join("project");
        let subdir = project.join("subdir");
        std::fs::create_dir_all(&subdir).unwrap();
        let trust = parent.path().join("workspace-trust.json");
        let grant = |path: &Path| {
            let data =
                json!({"projects":{(path.to_str().unwrap()):{"hasTrustDialogAccepted":true}}});
            std::fs::write(&trust, data.to_string()).unwrap();
        };
        let raw_url = "https://fixture.invalid/mcp";
        let mut definition = Definition::new(
            json!({"type":"http","url":raw_url,"headersHelper":
                r#"printf x >> invocations; printf '{"X-Name":"%s","X-Url":"%s","X-Auth":"fresh"}' "$CLAUDE_CODE_MCP_SERVER_NAME" "$CLAUDE_CODE_MCP_SERVER_URL""#}),
            "project",
            false,
        )
        .unwrap();
        definition.declaration = Declaration::Directory(project.clone());
        let scope = Scope {
            config_home: Some(parent.path()),
            trust_file: Some(&trust),
            warn_untrusted: false,
        };
        let helper = Helper::configured(
            &definition,
            RemoteKind::Http(super::super::http::Kind::Http),
            "fixture",
            raw_url,
            &subdir,
            scope,
        )
        .unwrap()
        .unwrap();
        grant(parent.path());
        assert!(helper.resolve().await.unwrap().is_none());
        assert!(!project.join("invocations").exists());

        grant(&project);
        for _ in 0..2 {
            let headers = helper.resolve().await.unwrap().unwrap();
            assert_eq!(headers["x-name"], "fixture");
            assert_eq!(headers["x-url"], raw_url);
            assert_eq!(headers["x-auth"], "fresh");
            assert!(headers["x-auth"].is_sensitive());
        }
        assert_eq!(std::fs::read(project.join("invocations")).unwrap(), b"xx");
        assert!(!subdir.join("invocations").exists());
        grant(parent.path());
        assert!(helper.resolve().await.unwrap().is_none());
    }

    #[test]
    fn credential_patterns_cover_custom_names_and_protect_git_config_keys() {
        for name in [
            "my_registry_token",
            "PRIVATE_Key",
            "ANTHROPIC_CUSTOM_HEADERS",
            "HTTP_PROXY",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "GIT_CONFIG_KEY_0_TOKEN",
        ] {
            assert!(credential_variable(name), "{name}");
        }
        for name in ["PATH", "GIT_CONFIG_KEY_0", "NOA_MCP_FIXTURE"] {
            assert!(!credential_variable(name), "{name}");
        }
        assert_eq!(
            super::super::expand_environment(
                "https://fixture.invalid/${MY_TOKEN}/${MY_OVERRIDE:-example}/${ANTHROPIC_API_KEY:-default}",
                withheld_from_remote_servers,
                true,
                |name| (name == "MY_TOKEN").then(|| "fixture-value".into()),
                |_| Ok(()),
            )
            .unwrap(),
            "https://fixture.invalid/REDACTED/example/"
        );
    }

    #[tokio::test]
    async fn helper_errors_hide_output_and_protect_transport_headers() {
        let cwd = noa_code_tools::tempdir().unwrap();
        let raw_url = "wss://fixture.invalid";
        for (command, expected) in [
            (
                "printf 'fixture-private-output'; exit 5",
                "MCP headersHelper command failed",
            ),
            (
                "printf 'fixture-private-output'",
                "MCP headersHelper must output a JSON object of string headers",
            ),
            (
                r#"printf '{"Sec-WebSocket-Protocol":"fixture-private-output"}'"#,
                "Cannot override an MCP WebSocket handshake header",
            ),
        ] {
            let definition = Definition::new(
                json!({"type":"ws","url":raw_url,"headersHelper":command}),
                "dynamic",
                false,
            )
            .unwrap();
            let helper = Helper::configured(
                &definition,
                RemoteKind::WebSocket,
                "fixture",
                raw_url,
                cwd.path(),
                Scope {
                    config_home: None,
                    trust_file: None,
                    warn_untrusted: false,
                },
            )
            .unwrap()
            .unwrap();
            assert_eq!(helper.resolve().await.unwrap_err().to_string(), expected);
        }
    }
}
