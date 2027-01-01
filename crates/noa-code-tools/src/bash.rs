use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Approval, ApprovalRequest, ManagedMonitorNetwork, PermissionMode, PermissionRules, PowerShell,
    ProtectedPaths, SandboxSettings, SkillPermissions, approval, bash_diff, bash_read,
    critical_removal, hooks, permissions, sandbox, shell_snapshot, subprocess,
};

#[cfg(target_os = "linux")]
mod pkill;
mod prepare;
mod process;
mod run;
mod tail;

#[cfg(target_os = "linux")]
pub(crate) use pkill::check_pkill_self;
use process::BashLaunch;
pub(crate) use process::reports_permission_denial;
pub use process::{BashProcess, BashProcessResult, ChildGroup};
use run::{bash_with_plugin_path, run_bash};
pub(crate) use run::{finished_output, timed_out_output};
pub(crate) use tail::{keep_tail, read_stream_tail, stream_tail};

pub(crate) const BASH_DEFAULT_TIMEOUT_SECS: u64 = 120;
pub(crate) const BASH_MAX_OUTPUT_CHARS: usize = 30_000;

fn default_bash_max_output_chars() -> usize {
    BASH_MAX_OUTPUT_CHARS
}

#[derive(Clone)]
pub struct Bash {
    pub(crate) mode: PermissionMode,
    approve: Approval,
    protected: ProtectedPaths,
    environment: Vec<(String, String)>,
    pub(crate) rules: Arc<PermissionRules>,
    availability: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    git_instructions: bool,
    default_powershell: Option<Box<PowerShell>>,
    git_attribution: String,
}

impl Bash {
    pub fn new(mode: PermissionMode, approve: Approval, protected: ProtectedPaths) -> Self {
        Self {
            mode,
            approve,
            protected,
            environment: Vec::new(),
            rules: Arc::default(),
            availability: None,
            git_instructions: false,
            default_powershell: None,
            git_attribution: String::new(),
        }
    }

    pub fn with_default_powershell(mut self, powershell: PowerShell) -> Self {
        self.default_powershell = Some(Box::new(powershell));
        self
    }

    pub fn default_powershell(&self) -> Option<&PowerShell> {
        self.default_powershell.as_deref()
    }

    pub fn with_environment(mut self, environment: Vec<(String, String)>) -> Self {
        self.environment = environment;
        self
    }

    pub fn with_git_instructions(mut self, enabled: bool) -> Self {
        self.git_instructions = enabled;
        self
    }

    pub fn with_git_attribution(mut self, instructions: String) -> Self {
        self.git_attribution = instructions;
        self
    }

    pub fn monitor_available(&self) -> bool {
        self.rules.permits_tool("Monitor")
    }

    pub fn check_monitor_socket_host(
        &self,
        host: &str,
        port: u16,
        managed: &ManagedMonitorNetwork,
    ) -> Result<(), ToolOutput> {
        self.rules.check_monitor_socket_host(host, port, managed)
    }

    pub async fn approve_monitor_socket(
        &self,
        target: &str,
        input: &Value,
    ) -> Result<Option<Value>, ToolOutput> {
        self.rules
            .monitor_socket_access()
            .check_input(
                self.approve,
                ApprovalRequest::Tool {
                    name: "Monitor",
                    target,
                },
                input,
            )
            .await
            .map(|replacement| replacement.map(|replacement| replacement.input))
    }

    pub fn with_permission_rules(mut self, rules: Arc<PermissionRules>) -> Self {
        self.rules = rules;
        self
    }

    pub fn with_availability(
        mut self,
        available: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.availability = Some(Arc::new(available));
        self
    }

    fn snapshot_shell(&self, shell: Option<PathBuf>) -> shell_snapshot::SnapshotShell {
        shell_snapshot::SnapshotShell {
            shell,
            environment: self.environment.clone(),
            env_scrub: self.rules.subprocess_env_scrub(),
        }
    }

    pub(crate) async fn run_command(
        &self,
        command: &str,
        timeout: Duration,
        cx: &ToolContext,
    ) -> ToolOutput {
        let sandbox = self.rules.sandbox_settings();
        if let Err(error) = self
            .command_access("Bash", command, sandbox.auto_allow())
            .check(
                self.approve,
                ApprovalRequest::Tool {
                    name: "Bash",
                    target: command,
                },
            )
        {
            return error;
        }
        self.execute(
            command,
            timeout,
            cx,
            None,
            BashExecution {
                retry_with_full_permissions: sandbox.allows_unsandboxed(),
                require_sandbox: sandbox.enabled(),
                strict_network: sandbox.strict_network(),
                denied: sandbox.enabled().then_some(&sandbox.denied),
                ..Default::default()
            },
        )
        .await
        .0
    }

    fn command_access(&self, name: &str, command: &str, auto_allow: bool) -> permissions::Access {
        use permissions::Access;
        let access = self.rules.bash_command_access(name, command, auto_allow);
        if access == Access::Ask && self.rules.prompts_disabled() {
            Access::Deny
        } else {
            access
        }
    }

    pub(crate) fn skill_command_access(
        &self,
        command: &str,
        cx: &ToolContext,
        skill: &SkillPermissions,
    ) -> permissions::Access {
        self.rules.skill_command_access(command, &cx.cwd, skill)
    }

    pub(crate) async fn execute_skill_command(
        &self,
        command: &str,
        cx: &ToolContext,
    ) -> ToolOutput {
        self.execute(
            command,
            Duration::from_secs(120),
            cx,
            hooks::shell_directory(),
            BashExecution::default(),
        )
        .await
        .0
    }

    pub(crate) async fn execute(
        &self,
        command: &str,
        timeout: Duration,
        cx: &ToolContext,
        directory: Option<Arc<dyn hooks::ShellDirectory>>,
        execution: BashExecution<'_>,
    ) -> (ToolOutput, Option<PathBuf>) {
        if !self.rules.can_use_bash() {
            return (
                ToolOutput::rejected("Bash is denied by the active permission or sandbox rules."),
                None,
            );
        }
        let env_scrub = self.rules.subprocess_env_scrub();
        if env_scrub && let Err(reason) = self.rules.check_script_caps(command) {
            return (ToolOutput::rejected(reason), None);
        }
        let sandbox = self.rules.sandbox_settings();
        let mut policy = sandbox.bash_policy();
        policy.block_network_sockets |= execution.strict_network;
        if let Some(denied) = execution.denied {
            policy.denied.extend(denied);
        }
        let mode = self
            .rules
            .bash_sandbox_mode(self.mode, sandbox.enabled() || execution.require_sandbox);
        let directories = match self.rules.bash_directories(&cx.cwd) {
            Ok(directories) => directories,
            Err(error) => {
                return (ToolOutput::rejected(error.to_string()), None);
            }
        };
        let maintain_project_dir = self.rules.maintain_project_working_dir();
        let current = directory.as_ref().and_then(|session| session.current());
        let cwd = self
            .working_directory(
                cx,
                directory.as_ref(),
                current.as_deref(),
                maintain_project_dir,
            )
            .await;
        if let Some(refusal) =
            self.launch_refusal(command, cx, cwd, &directories, &policy, &execution)
        {
            return (refusal, None);
        }
        let shell = self.rules.bash_shell();
        let snapshot = match self.rules.shell_snapshot() {
            Some(snapshot) => snapshot.script(self.snapshot_shell(shell.clone())).await,
            None => Arc::default(),
        };
        let shell_environment = self.rules.shell_environment();
        let (startup, mut plugin_bins) = shell_environment.startup();
        let peer_socket = shell_environment.peer_socket();
        let session_id = shell_environment.session_id().current();
        let claude_pid = std::process::id();
        self.retain_usable_plugin_bins(&mut plugin_bins);
        let evaluated;
        let shell_command = if snapshot.is_empty() || !shell_snapshot::is_zsh(shell.as_deref()) {
            command
        } else {
            evaluated = format!("builtin eval {}", subprocess::shell_quote(command));
            &evaluated
        };
        let script = bash_with_plugin_path(shell_command, &plugin_bins);
        let read = (execution.observe_reads && startup.is_empty())
            .then(|| bash_read::BashRead::start(command, cwd, &plugin_bins, &self.rules))
            .flatten();
        let edit_diff = (execution.observe_reads
            && mode != PermissionMode::ReadOnly
            && self.rules.bash_edit_diff_enabled())
        .then(|| bash_diff::BashEditDiff::start(cwd, command))
        .flatten();
        let max_output_chars = self.rules.bash_output_max_chars();
        let shell_prefix = self.rules.shell_prefix();
        let plain_environment = startup.is_empty() && self.environment.is_empty();
        let startup = [&snapshot[..], &startup[..]].concat();
        let mut launch = BashLaunch {
            workspace: &cx.cwd,
            cwd,
            environment: &self.environment,
            peer_socket,
            session_id: session_id.as_deref(),
            claude_pid,
            startup: &startup,
            track_directory: directory.is_some() && !maintain_project_dir,
            observed: None,
            view: read.as_ref().map(bash_read::BashRead::output),
            viewed_text: false,
            policy,
            max_output_chars,
            shell,
            shell_prefix,
            env_scrub,
        };
        let mut result = hooks::observe_bash(
            cwd,
            command,
            plain_environment,
            Box::pin(run_bash(
                &script,
                timeout,
                mode,
                &self.protected,
                &directories,
                &mut launch,
            )),
        )
        .await;
        if execution.retry_with_full_permissions
            && self.may_retry_unsandboxed(&launch.policy, &sandbox, mode, &result)
        {
            match approval::request_result(self.approve, ApprovalRequest::Command(command)) {
                Ok(true)
                    if self.rules.sandbox_settings().allows_unsandboxed()
                        && self.rules.can_use_bash()
                        && self.rules.sandbox_mode(self.mode) != PermissionMode::ReadOnly =>
                {
                    result = hooks::observe_bash(
                        cwd,
                        command,
                        plain_environment,
                        Box::pin(run_bash(
                            &script,
                            timeout,
                            PermissionMode::Full,
                            &ProtectedPaths::default(),
                            &[],
                            &mut launch,
                        )),
                    )
                    .await;
                }
                Ok(_) => {}
                Err(error) => {
                    result.content.push_str("\n\n");
                    result.content.push_str(&error.content);
                }
            }
        }
        if let (Some(observer), Some(path)) = (directory, launch.observed.as_deref())
            && path != cwd
        {
            self.retain_directory(cx, cwd, observer, path, &mut result)
                .await;
        }
        let backgrounded = hooks::shell_output()
            .as_ref()
            .is_some_and(hooks::ShellOutput::backgrounded);
        if let Some(diff) =
            edit_diff.and_then(|diff| (!backgrounded).then(|| diff.finish()).flatten())
        {
            attach_edit_diff(&mut result, diff);
        }
        let viewed_text = launch.viewed_text && !backgrounded;
        let path = read
            .filter(|_| viewed_text)
            .and_then(|read| read.finish(&self.rules));
        (result, path)
    }

    fn launch_refusal(
        &self,
        command: &str,
        cx: &ToolContext,
        cwd: &Path,
        directories: &[PathBuf],
        policy: &sandbox::BashPolicy,
        execution: &BashExecution<'_>,
    ) -> Option<ToolOutput> {
        let mut review_roots = directories.to_vec();
        review_roots.extend(
            policy
                .write_paths
                .iter()
                .map(|grant| grant.path().to_owned()),
        );
        let skip_removal = self.skips_critical_removal("Bash", command);
        if !skip_removal
            && let Some(warning) = critical_removal::check(command, &cx.cwd, cwd, &review_roots)
            && !execution
                .reviewed_removal
                .is_some_and(|(reviewed_cwd, reviewed)| reviewed_cwd == cwd && *reviewed == warning)
        {
            return Some(ToolOutput::rejected(format!(
                "{warning}. Review the command before retrying."
            )));
        }
        #[cfg(target_os = "linux")]
        if let Some(refusal) = check_pkill_self(command, std::process::id()) {
            return Some(ToolOutput::error(refusal));
        }
        None
    }

    fn retain_usable_plugin_bins(&self, plugin_bins: &mut Vec<PathBuf>) {
        plugin_bins.retain(|path| {
            !path.as_os_str().as_bytes().contains(&b':')
                && self.rules.permits_context_file(path)
                && path.canonicalize().is_ok_and(|resolved| resolved == *path)
                && path.is_dir()
        });
    }

    async fn working_directory<'a>(
        &self,
        cx: &'a ToolContext,
        directory: Option<&Arc<dyn hooks::ShellDirectory>>,
        current: Option<&'a Path>,
        maintain_project_dir: bool,
    ) -> &'a Path {
        if maintain_project_dir {
            if let (Some(observer), Some(path)) = (directory, current)
                && path != cx.cwd
            {
                observer.changed(path, &cx.cwd).await;
            }
            &cx.cwd
        } else {
            match current {
                Some(path)
                    if self
                        .rules
                        .change_directory_target(&cx.cwd, path)
                        .is_ok_and(|target| target == path) =>
                {
                    path
                }
                Some(path) => {
                    if let Some(observer) = directory {
                        observer.changed(path, &cx.cwd).await;
                    }
                    &cx.cwd
                }
                None => &cx.cwd,
            }
        }
    }

    fn may_retry_unsandboxed(
        &self,
        policy: &sandbox::BashPolicy,
        sandbox: &SandboxSettings,
        mode: PermissionMode,
        result: &ToolOutput,
    ) -> bool {
        !policy.block_network_sockets
            && policy.denied.is_empty()
            && sandbox.allows_unsandboxed()
            && self.rules.sandbox_settings().allows_unsandboxed()
            && result.content.starts_with("exit: ")
            && mode != PermissionMode::ReadOnly
            && !self.rules.isolated_worktree()
            && self.rules.sandbox_mode(self.mode) != PermissionMode::ReadOnly
            && !self.rules.prompts_disabled()
            && (mode == PermissionMode::WorkspaceWrite || !self.protected.0.is_empty())
            && result.is_error
            && reports_permission_denial(&result.content)
    }

    async fn retain_directory(
        &self,
        cx: &ToolContext,
        cwd: &Path,
        observer: Arc<dyn hooks::ShellDirectory>,
        path: &Path,
        result: &mut ToolOutput,
    ) {
        match self.rules.change_directory_target(&cx.cwd, path) {
            Ok(new) if new != cwd => observer.changed(cwd, &new).await,
            Ok(_) => {}
            Err(error) => {
                let notice = format!("Cannot retain the Bash working directory: {error}");
                result.content.push('\n');
                result.content.push_str(&notice);
                if hooks::shell_output().is_some_and(|output| output.separate_streams())
                    && let noa_code_core::ToolDisposition::Completed(Some(response)) =
                        &mut result.disposition
                {
                    response["directoryError"] = json!(notice);
                }
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct BashExecution<'a> {
    pub(crate) retry_with_full_permissions: bool,
    pub(crate) require_sandbox: bool,
    pub(crate) strict_network: bool,
    pub(crate) denied: Option<&'a sandbox::PathDenials>,
    pub(crate) observe_reads: bool,
    pub(crate) reviewed_removal: Option<(&'a Path, &'a critical_removal::RemovalWarning)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BashInput {
    command: String,
    timeout_secs: Option<u64>,
    timeout: Option<u64>,
    #[serde(default)]
    run_in_background: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MonitorInput {
    command: String,
    description: String,
    timeout_ms: Option<u64>,
}

pub struct PreparedBash {
    bash: Bash,
    input: BashInput,
    reviewed_removal: Option<(PathBuf, critical_removal::RemovalWarning)>,
    require_sandbox: bool,
    allow_unsandboxed: bool,
    strict_network: bool,
    denied: sandbox::PathDenials,
}

impl PreparedBash {
    pub fn with_environment(mut self, environment: Vec<(String, String)>) -> Self {
        self.bash = self.bash.with_environment(environment);
        self
    }

    pub fn command(&self) -> &str {
        &self.input.command
    }

    pub fn starts_in_background(&self) -> bool {
        self.input.run_in_background
    }

    pub fn timeout(&self) -> Duration {
        self.requested_timeout()
            .unwrap_or(Duration::from_secs(BASH_DEFAULT_TIMEOUT_SECS))
    }

    pub fn requested_timeout(&self) -> Option<Duration> {
        self.input
            .timeout
            .map(Duration::from_millis)
            .or_else(|| self.input.timeout_secs.map(Duration::from_secs))
    }

    pub async fn run(self, context: &ToolContext) -> ToolOutput {
        self.run_with_file_access(context).await.0
    }

    pub async fn run_with_file_access(
        self,
        context: &ToolContext,
    ) -> (ToolOutput, Option<PathBuf>) {
        self.bash
            .execute(
                self.command(),
                self.timeout(),
                context,
                hooks::shell_directory(),
                BashExecution {
                    retry_with_full_permissions: self.allow_unsandboxed,
                    require_sandbox: self.require_sandbox,
                    strict_network: self.strict_network,
                    denied: Some(&self.denied),
                    observe_reads: !self.starts_in_background(),
                    reviewed_removal: self
                        .reviewed_removal
                        .as_ref()
                        .map(|(cwd, warning)| (cwd.as_path(), warning)),
                },
            )
            .await
    }

    pub async fn run_monitor(self, context: &ToolContext, timeout: Duration) -> ToolOutput {
        self.bash
            .execute(
                self.command(),
                timeout,
                context,
                hooks::shell_directory(),
                BashExecution {
                    require_sandbox: self.require_sandbox,
                    strict_network: self.strict_network,
                    denied: Some(&self.denied),
                    reviewed_removal: self
                        .reviewed_removal
                        .as_ref()
                        .map(|(cwd, warning)| (cwd.as_path(), warning)),
                    ..Default::default()
                },
            )
            .await
            .0
    }
}

#[async_trait]
impl Tool for Bash {
    fn available(&self) -> bool {
        self.rules.can_use_bash()
            && self
                .availability
                .as_ref()
                .is_none_or(|available| available())
    }

    fn result_char_limit(&self, _output: &ToolOutput) -> usize {
        noa_code_core::TOOL_RESULT_MAX_CHARS
            .max(self.rules.bash_output_max_chars().saturating_add(1_024))
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    fn interruptible(&self) -> bool {
        true
    }

    fn on_streaming_call(&self) {
        if self.rules.shell_head_start()
            && self.available()
            && let Some(snapshot) = self.rules.shell_snapshot()
        {
            snapshot.start(self.snapshot_shell(self.rules.bash_shell()));
        }
    }

    fn spec(&self) -> ToolSpec {
        let mut description = String::from(
            "Run a command with bash -c in the working directory. \
             Returns the exit code, then stdout and stderr; long output keeps its tail.",
        );
        if self.git_instructions {
            description.push_str(
                "\n\nFollow the repository's Git workflow. Create commits only when the user requests them. \
                 Stage only the intended files, exclude secrets, and check git diff --cached before committing. \
                 Preserve hooks and existing history.\n\n\
                 When asked to open a pull request, base its description on the branch's full diff against \
                 its base. Push the branch when authorized, use gh pr create for GitHub, and report the resulting URL.",
            );
            if !self.git_attribution.is_empty() {
                description.push_str("\n\n");
                description.push_str(&self.git_attribution);
            }
        }
        ToolSpec {
            name: "bash".into(),
            description,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "timeout": {"type": "integer", "minimum": 1, "description": "Timeout in milliseconds. Default 120000"},
                    "timeout_secs": {"type": "integer", "minimum": 1, "description": "Timeout in seconds. Ignored when timeout is set"}
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        }
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        self.run_with_file_access(input, cx).await.0
    }

    async fn run_with_file_access(
        &self,
        input: Value,
        cx: &ToolContext,
    ) -> (ToolOutput, Option<PathBuf>) {
        match self.prepare(input, false, cx).await {
            Ok(prepared) => prepared.run_with_file_access(cx).await,
            Err(error) => (error, None),
        }
    }
}

fn attach_edit_diff(result: &mut ToolOutput, diff: Value) {
    match &mut result.disposition {
        noa_code_core::ToolDisposition::Completed(Some(response)) => {
            response["bashEditDiff"] = diff;
        }
        noa_code_core::ToolDisposition::Completed(slot @ None) => {
            *slot = Some(json!({"bashEditDiff": diff}));
        }
        noa_code_core::ToolDisposition::Rejected => {}
    }
}
