use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Bash, PermissionMode, ProtectedPaths, parse, reports_permission_denial};
use crate::{Approval, PermissionRules};

#[derive(Clone)]
pub struct VerificationPlan {
    pub command: String,
    pub full: String,
    pub environment: Vec<(String, String)>,
    pub needs_unsandboxed: Vec<String>,
}

#[derive(Clone)]
pub struct Verify {
    bash: Bash,
    command: String,
    full_command: String,
    needs_unsandboxed: Vec<String>,
}

impl Verify {
    pub fn new(
        plan: VerificationPlan,
        mode: PermissionMode,
        approve: Approval,
        protected: ProtectedPaths,
    ) -> Self {
        Self {
            bash: Bash::new(mode, approve, protected).with_environment(plan.environment),
            command: plan.command,
            full_command: plan.full,
            needs_unsandboxed: plan.needs_unsandboxed,
        }
    }

    pub fn with_permission_rules(mut self, rules: Arc<PermissionRules>) -> Self {
        self.bash = self.bash.with_permission_rules(rules);
        self
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifyInput {
    #[serde(default)]
    full: bool,
}

#[async_trait]
impl Tool for Verify {
    fn available(&self) -> bool {
        self.bash.rules.permits_tool("verify")
            && self.bash.rules.sandbox_mode(self.bash.mode) != PermissionMode::ReadOnly
            && !self.bash.rules.shell_approval_required()
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    fn interruptible(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "verify".into(),
            description: "Run the project's verification before declaring completion. Set full for the full suite.".into(),
            input_schema: json!({
                "type":"object","properties":{"full":{"type":"boolean"}},"additionalProperties":false,
            }),
        }
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        if !self.available() {
            return ToolOutput::error("Verification unavailable under the active permission mode.");
        }
        let input: VerifyInput = match parse(input) {
            Ok(input) => input,
            Err(e) => return e,
        };
        let command = if input.full {
            &self.full_command
        } else {
            &self.command
        };
        let mut outcome = self
            .bash
            .run_command(command, Duration::from_secs(1800), cx)
            .await;
        if !outcome.is_error {
            return outcome;
        }
        let checks: Vec<String> = outcome
            .content
            .lines()
            .filter_map(|line| line.trim().strip_prefix("verify: FAILED: "))
            .flat_map(str::split_whitespace)
            .take(16)
            .map(str::to_owned)
            .collect();
        for check in checks {
            if let Some(tail) = read_log_tail(&cx.cwd, &check) {
                outcome
                    .content
                    .push_str(&format!("\n\n.verify/{check}.log\n{tail}"));
            }
        }
        if !self.bash.rules.isolated_worktree()
            && reports_permission_denial(&outcome.content)
            && !self.needs_unsandboxed.is_empty()
        {
            outcome.content.push_str(&format!(
                "\nThese packages need local IPC access during tests: {}. Request command approval before retrying outside the sandbox.",
                self.needs_unsandboxed.join(", "),
            ));
        }
        outcome
    }
}

fn read_log_tail(cwd: &Path, check: &str) -> Option<String> {
    if check.is_empty()
        || !check
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
    {
        return None;
    }
    let directory = cwd.join(".verify");
    let path = directory.join(format!("{check}.log")).canonicalize().ok()?;
    if !path.starts_with(directory) || !path.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let end = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(end.saturating_sub(4_096))).ok()?;
    let mut bytes = Vec::new();
    file.take(4_096).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn verification_executes_configured_variant_with_environment_and_failure_log() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().canonicalize().unwrap();
        std::fs::create_dir(cwd.join(".verify")).unwrap();
        let verifier = Verify::new(
            VerificationPlan {
                command: "test \"$CARGO_NET_OFFLINE\" = true && printf 'verify: ok\\n'".into(),
                full: "printf details > .verify/unit.log; printf 'verify: FAILED: unit\\n'; exit 1"
                    .into(),
                environment: vec![("CARGO_NET_OFFLINE".into(), "true".into())],
                needs_unsandboxed: vec![],
            },
            PermissionMode::Full,
            |_| false,
            ProtectedPaths::default(),
        );
        let context = ToolContext { cwd };
        let quick = verifier.run(json!({}), &context).await;
        assert!(!quick.is_error && quick.content.contains("verify: ok"));
        let full = verifier.run(json!({"full":true}), &context).await;
        assert!(
            full.is_error && full.content.contains(".verify/unit.log\ndetails"),
            "{full:?}"
        );
    }
}
