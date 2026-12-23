use std::collections::BTreeMap;
use std::sync::RwLock;

use serde_json::Value;

static SHELL_PREFIX_OVERRIDE: RwLock<Option<Option<String>>> = RwLock::new(None);
static ENV_SCRUB_OVERRIDE: RwLock<Option<bool>> = RwLock::new(None);

pub fn set_shell_prefix(prefix: Option<String>) {
    *SHELL_PREFIX_OVERRIDE.write().expect("shell prefix") = Some(prefix);
}

pub fn set_subprocess_env_scrub(enabled: Option<bool>) {
    *ENV_SCRUB_OVERRIDE.write().expect("env scrub") = enabled;
}

pub fn effective_shell_prefix() -> Option<String> {
    if let Some(configured) = SHELL_PREFIX_OVERRIDE.read().expect("shell prefix").clone() {
        return configured.filter(|value| !value.trim().is_empty());
    }
    std::env::var("CLAUDE_CODE_SHELL_PREFIX")
        .ok()
        .filter(|value| !value.trim().is_empty())
}

pub fn effective_subprocess_env_scrub() -> bool {
    if let Some(enabled) = *ENV_SCRUB_OVERRIDE.read().expect("env scrub") {
        return enabled;
    }
    std::env::var_os("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB").is_some_and(|value| value == "1")
}

pub fn shell_quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for ch in text.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

pub fn wrap_shell_command(prefix: &str, command_line: &str) -> String {
    format!("{} {}", prefix.trim(), shell_quote(command_line))
}

pub fn shell_command_line(program: &str, args: &[String]) -> String {
    let mut line = shell_quote(program);
    for arg in args {
        line.push(' ');
        line.push_str(&shell_quote(arg));
    }
    line
}

#[derive(Debug, PartialEq, Eq)]
pub enum EnvScrubAction {
    Remove(String),
    Replace(String, String),
}

pub fn scrub_env_entries<I>(vars: I) -> Vec<EnvScrubAction>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut actions = Vec::new();
    for (key, value) in vars {
        if is_scrub_allowlisted(&key) {
            continue;
        }
        if is_registry_url_var(&key) {
            if let Some(sanitized) = strip_url_userinfo(&value) {
                actions.push(EnvScrubAction::Replace(key, sanitized));
            }
            continue;
        }
        if is_always_scrubbed_name(&key)
            || looks_like_credential_name(&key)
            || looks_like_credential_value(&value)
        {
            actions.push(EnvScrubAction::Remove(key));
        }
    }
    actions
}

pub fn apply_env_scrub(command: &mut tokio::process::Command) {
    let vars: Vec<(String, String)> = std::env::vars().collect();
    for action in scrub_env_entries(vars) {
        match action {
            EnvScrubAction::Remove(key) => {
                command.env_remove(key);
            }
            EnvScrubAction::Replace(key, value) => {
                command.env(key, value);
            }
        }
    }
}

fn is_scrub_allowlisted(key: &str) -> bool {
    matches!(
        key,
        "GITHUB_TOKEN"
            | "GH_TOKEN"
            | "GH_ENTERPRISE_TOKEN"
            | "GITHUB_ENTERPRISE_TOKEN"
            | "HTTP_PROXY"
            | "HTTPS_PROXY"
            | "ALL_PROXY"
            | "NO_PROXY"
            | "http_proxy"
            | "https_proxy"
            | "all_proxy"
            | "no_proxy"
            | "GIT_CONFIG_COUNT"
    ) || key.starts_with("GIT_CONFIG_KEY_")
        || key.starts_with("GIT_CONFIG_VALUE_")
}

fn is_registry_url_var(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "PIP_INDEX_URL"
            | "PIP_EXTRA_INDEX_URL"
            | "NPM_CONFIG_REGISTRY"
            | "UV_INDEX_URL"
            | "UV_EXTRA_INDEX_URL"
            | "YARN_NPM_REGISTRY_SERVER"
    ) || upper.ends_with("_INDEX_URL")
        || upper.ends_with("_REGISTRY")
        || upper.ends_with("_REGISTRY_URL")
}

fn strip_url_userinfo(value: &str) -> Option<String> {
    let scheme_end = value.find("://")?;
    let scheme = &value[..scheme_end];
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let after_scheme = &value[scheme_end + 3..];
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let at = authority.rfind('@')?;
    let host_and_rest = &after_scheme[at + 1..];
    Some(format!("{scheme}://{host_and_rest}"))
}

fn is_always_scrubbed_name(key: &str) -> bool {
    matches!(
        key,
        "CLAUDE_CONFIG_DIR"
            | "ANTHROPIC_API_KEY"
            | "ANTHROPIC_AUTH_TOKEN"
            | "ANTHROPIC_AWS_API_KEY"
            | "ANTHROPIC_IDENTITY_TOKEN"
            | "ANTHROPIC_IDENTITY_TOKEN_FILE"
            | "ANTHROPIC_FOUNDRY_API_KEY"
            | "ANTHROPIC_FOUNDRY_AUTH_TOKEN"
            | "CLAUDE_CODE_SESSION_ACCESS_TOKEN"
            | "CLAUDE_CODE_OAUTH_TOKEN"
            | "CLAUDE_CODE_OAUTH_REFRESH_TOKEN"
            | "AWS_ACCESS_KEY_ID"
            | "AWS_SECRET_ACCESS_KEY"
            | "AWS_SESSION_TOKEN"
            | "AWS_SECURITY_TOKEN"
            | "AWS_BEARER_TOKEN_BEDROCK"
            | "OPENAI_API_KEY"
            | "TYPESAFE_API_KEY"
            | "GOOGLE_APPLICATION_CREDENTIALS"
            | "AZURE_CLIENT_SECRET"
    )
}

fn looks_like_credential_name(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    [
        "_API_KEY",
        "_APIKEY",
        "_SECRET",
        "_SECRET_KEY",
        "_ACCESS_KEY",
        "_ACCESS_KEY_ID",
        "_PRIVATE_KEY",
        "_TOKEN",
        "_PASSWORD",
        "_PASSWD",
        "_CREDENTIAL",
        "_CREDENTIALS",
        "_AUTH_TOKEN",
        "_CLIENT_SECRET",
    ]
    .iter()
    .any(|suffix| upper.ends_with(suffix))
        || matches!(
            upper.as_str(),
            "API_KEY"
                | "APIKEY"
                | "SECRET"
                | "SECRET_KEY"
                | "PASSWORD"
                | "PASSWD"
                | "PRIVATE_KEY"
                | "AUTH_TOKEN"
                | "ACCESS_TOKEN"
        )
}

fn looks_like_credential_value(value: &str) -> bool {
    if has_url_password(value) {
        return true;
    }
    if value.starts_with("sk-ant-")
        || value.starts_with("sk-proj-")
        || value.starts_with("AKIA") && value.len() == 20
        || value.starts_with("ASIA") && value.len() == 20
        || value.starts_with("-----BEGIN ")
    {
        return true;
    }
    false
}

fn has_url_password(value: &str) -> bool {
    let Some(scheme_end) = value.find("://") else {
        return false;
    };
    let scheme = &value[..scheme_end];
    if scheme.is_empty()
        || !scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        return false;
    }
    let after_scheme = &value[scheme_end + 3..];
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let Some(at) = authority.rfind('@') else {
        return false;
    };
    let userinfo = &authority[..at];
    userinfo.contains(':') && !userinfo.ends_with(':')
}

pub fn parse_script_caps(raw: &str) -> Option<BTreeMap<String, usize>> {
    let Value::Object(map) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    let mut caps = BTreeMap::new();
    for (key, value) in map {
        if key.is_empty() {
            continue;
        }
        if let Some(limit) = value.as_u64().and_then(|n| usize::try_from(n).ok()) {
            caps.insert(key, limit);
        }
    }
    Some(caps)
}

#[derive(Default)]
pub(crate) struct ScriptCapTracker {
    limits: Option<BTreeMap<String, usize>>,
    counts: BTreeMap<String, usize>,
}

impl ScriptCapTracker {
    pub(crate) fn set_limits(&mut self, limits: BTreeMap<String, usize>) {
        self.limits = Some(limits);
    }

    pub(crate) fn check_and_record(&mut self, command: &str) -> Result<(), String> {
        let limits = match &self.limits {
            Some(limits) => limits,
            None => {
                let parsed = std::env::var("CLAUDE_CODE_SCRIPT_CAPS")
                    .ok()
                    .and_then(|raw| parse_script_caps(&raw))
                    .unwrap_or_default();
                self.limits.insert(parsed)
            }
        };
        if limits.is_empty() {
            return Ok(());
        }
        let matched: Vec<(&String, usize)> = limits
            .iter()
            .filter(|(pattern, _)| command.contains(pattern.as_str()))
            .map(|(pattern, &limit)| (pattern, limit))
            .collect();
        for (pattern, limit) in &matched {
            let count = self.counts.get(*pattern).copied().unwrap_or(0);
            if count >= *limit {
                return Err(format!(
                    "Script invocation limit reached for {pattern:?} ({limit} calls per session)."
                ));
            }
        }
        for (pattern, _) in matched {
            *self.counts.entry(pattern.clone()).or_insert(0) += 1;
        }
        Ok(())
    }
}

#[cfg(unix)]
pub fn write_executable(
    path: impl AsRef<std::path::Path>,
    contents: impl AsRef<[u8]>,
) -> std::io::Result<()> {
    use std::io::Write;

    let path = path.as_ref();
    let mut writer = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 700 \"$1\"", "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    let written = writer
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(contents.as_ref());
    let status = writer.wait()?;
    written?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "writing {} failed: {status}",
            path.display()
        )))
    }
}

#[cfg(unix)]
pub fn write_started_script(path: impl AsRef<std::path::Path>, body: &str) -> std::io::Result<()> {
    const START_ONLY: &str = "NOA_FIXTURE_START_ONLY";

    let path = path.as_ref();
    write_executable(
        path,
        format!("#!/bin/sh\nif [ \"${{{START_ONLY}-}}\" ]; then exit 0; fi\n{body}\n"),
    )?;
    let status = std::process::Command::new(path)
        .env(START_ONLY, "1")
        .stdin(std::process::Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "starting {} failed: {status}",
            path.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_started_script_runs_its_body_only_when_called_after_it_is_written() {
        let directory = crate::tempdir().unwrap();
        let script = directory.path().join("helper");
        let calls = directory.path().join("calls");
        write_started_script(&script, "printf '%s\\n' \"$2\" >> \"$1\"\nexit 3").unwrap();
        assert!(!calls.exists());
        let status = std::process::Command::new(&script)
            .arg(&calls)
            .arg("first")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(3));
        assert_eq!(std::fs::read_to_string(&calls).unwrap(), "first\n");
    }

    #[test]
    fn env_scrub_removes_credentials_strips_registry_passwords_and_preserves_allowlist() {
        let entries = vec![
            ("ANTHROPIC_API_KEY".into(), "sk-ant-test".into()),
            ("AWS_SECRET_ACCESS_KEY".into(), "secret".into()),
            ("NPM_TOKEN".into(), "tok".into()),
            ("DB_PASSWORD".into(), "pw".into()),
            ("CLAUDE_CONFIG_DIR".into(), "/home/u/.claude".into()),
            (
                "DATABASE_URL".into(),
                "postgres://user:pass@db.internal:5432/app".into(),
            ),
            (
                "PIP_INDEX_URL".into(),
                "https://alice:s3cr3t@pypi.example.com/simple".into(),
            ),
            (
                "NPM_CONFIG_REGISTRY".into(),
                "https://bob:pw@npm.example.com/".into(),
            ),
            ("GITHUB_TOKEN".into(), "ghp_allowed".into()),
            ("GH_TOKEN".into(), "ghp_allowed2".into()),
            ("HTTPS_PROXY".into(), "http://u:p@proxy.local:8080".into()),
            ("GIT_CONFIG_COUNT".into(), "1".into()),
            ("GIT_CONFIG_KEY_0".into(), "http.extraHeader".into()),
            ("GIT_CONFIG_VALUE_0".into(), "Authorization: x".into()),
            ("ORDINARY_VAR".into(), "plain-value".into()),
        ];
        let actions = scrub_env_entries(entries);
        assert!(actions.contains(&EnvScrubAction::Remove("ANTHROPIC_API_KEY".into())));
        assert!(actions.contains(&EnvScrubAction::Remove("AWS_SECRET_ACCESS_KEY".into())));
        assert!(actions.contains(&EnvScrubAction::Remove("NPM_TOKEN".into())));
        assert!(actions.contains(&EnvScrubAction::Remove("DB_PASSWORD".into())));
        assert!(actions.contains(&EnvScrubAction::Remove("CLAUDE_CONFIG_DIR".into())));
        assert!(actions.contains(&EnvScrubAction::Remove("DATABASE_URL".into())));
        assert!(actions.contains(&EnvScrubAction::Replace(
            "PIP_INDEX_URL".into(),
            "https://pypi.example.com/simple".into(),
        )));
        assert!(actions.contains(&EnvScrubAction::Replace(
            "NPM_CONFIG_REGISTRY".into(),
            "https://npm.example.com/".into(),
        )));
        for kept in [
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "HTTPS_PROXY",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
            "ORDINARY_VAR",
        ] {
            assert!(
                !actions.iter().any(|action| match action {
                    EnvScrubAction::Remove(key) | EnvScrubAction::Replace(key, _) => key == kept,
                }),
                "{kept} should be preserved"
            );
        }
    }

    #[test]
    fn script_caps_enforce_per_session_substring_limits() {
        let mut tracker = ScriptCapTracker::default();
        tracker.set_limits(parse_script_caps(r#"{"deploy.sh": 2}"#).unwrap());
        assert!(tracker.check_and_record("./scripts/deploy.sh prod").is_ok());
        assert!(
            tracker
                .check_and_record("./scripts/deploy.sh $(evil)")
                .is_ok()
        );
        let third = tracker.check_and_record("bash deploy.sh");
        assert!(third.is_err());
        assert!(tracker.check_and_record("echo ok").is_ok());
    }

    #[test]
    fn shell_prefix_wraps_command_as_single_quoted_argument() {
        assert_eq!(
            wrap_shell_command("/opt/audit.sh", "echo 'hi'"),
            "/opt/audit.sh 'echo '\\''hi'\\'''"
        );
        assert_eq!(
            shell_command_line("npx", &["-y".into(), "mcp-pkg".into()]),
            "'npx' '-y' 'mcp-pkg'"
        );
    }

    #[cfg(unix)]
    #[test]
    fn scripts_written_while_other_threads_fork_run_without_text_file_busy() {
        use std::os::unix::process::CommandExt;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let directory = crate::tempdir().unwrap();
        let running = Arc::new(AtomicBool::new(true));
        let forkers: Vec<_> = (0..16)
            .map(|_| {
                let running = Arc::clone(&running);
                std::thread::spawn(move || {
                    while running.load(Ordering::Relaxed) {
                        let mut child = std::process::Command::new("true");
                        unsafe {
                            child.pre_exec(|| {
                                std::thread::sleep(std::time::Duration::from_millis(20));
                                Ok(())
                            });
                        }
                        child.status().unwrap();
                    }
                })
            })
            .collect();
        let failures: Vec<_> = (0..300)
            .filter_map(|index| {
                let script = directory.path().join(format!("fixture-{index}"));
                write_executable(&script, "#!/bin/sh\nexit 0\n").unwrap();
                std::process::Command::new(&script).status().err()
            })
            .map(|error| error.to_string())
            .collect();
        running.store(false, Ordering::Relaxed);
        for forker in forkers {
            forker.join().unwrap();
        }
        assert_eq!(failures, Vec::<String>::new());
    }
}
