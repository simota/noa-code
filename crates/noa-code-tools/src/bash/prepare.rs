use std::path::Path;

use noa_code_core::{ToolContext, ToolOutput};
use serde_json::Value;

use super::{Bash, BashInput, MonitorInput, PreparedBash};
use crate::{
    ApprovalRequest, ClaudePermissionMode, PermissionMode, PermissionPhase, PermissionReplacement,
    RemovalApproval, approval, critical_removal, hooks, parse, permissions, sandbox,
};

impl Bash {
    pub async fn prepare(
        &self,
        input: Value,
        background_supported: bool,
        cx: &ToolContext,
    ) -> Result<PreparedBash, ToolOutput> {
        self.prepare_with("Bash", input, cx, |input| {
            let args: BashInput = parse(input)?;
            if args.timeout_secs == Some(0) {
                return Err(ToolOutput::rejected("timeout_secs must be at least 1"));
            }
            if args.timeout == Some(0) {
                return Err(ToolOutput::rejected(
                    "timeout must be at least 1 millisecond",
                ));
            }
            if args.timeout.is_some() && args.timeout_secs.is_some() {
                return Err(ToolOutput::rejected("Use one of timeout or timeout_secs."));
            }
            if args.run_in_background && !background_supported {
                return Err(ToolOutput::rejected(
                    "Background Bash is unavailable in this session.",
                ));
            }
            Ok(args)
        })
        .await
    }

    pub async fn prepare_monitor(
        &self,
        input: Value,
        max_ms: u64,
        cx: &ToolContext,
    ) -> Result<(PreparedBash, String), ToolOutput> {
        let mut description = String::new();
        let prepared = self
            .prepare_with("Monitor", input, cx, |input| {
                let args: MonitorInput = parse(input)?;
                if args.command.trim().is_empty() || args.description.trim().is_empty() {
                    return Err(ToolOutput::rejected(
                        "Monitor requires a command and description.",
                    ));
                }
                let timeout = args.timeout_ms.unwrap_or(300_000);
                if !(1..=3_600_000).contains(&timeout) {
                    return Err(ToolOutput::rejected(
                        "Monitor timeout_ms must be between 1 and 3600000.",
                    ));
                }
                description = args.description;
                Ok(BashInput {
                    command: args.command,
                    timeout: Some(timeout.min(max_ms)),
                    timeout_secs: None,
                    run_in_background: true,
                })
            })
            .await?;
        Ok((prepared, description))
    }

    async fn prepare_with(
        &self,
        name: &'static str,
        mut input: Value,
        cx: &ToolContext,
        mut parse_input: impl FnMut(Value) -> Result<BashInput, ToolOutput>,
    ) -> Result<PreparedBash, ToolOutput> {
        let mut args = parse_input(input.clone())?;
        let sandbox = self.rules.sandbox_settings();
        let auto_allow = sandbox.auto_allow();
        let access = self.command_access(name, &args.command, auto_allow);
        access.reject_denial()?;
        let cwd = hooks::shell_directory()
            .and_then(|directory| directory.current())
            .filter(|path| {
                self.rules
                    .change_directory_target(&cx.cwd, path)
                    .is_ok_and(|target| target == *path)
            })
            .unwrap_or_else(|| cx.cwd.clone());
        let mut directories = self.rules.additional_directories();
        if sandbox.enabled() {
            directories.extend(sandbox.write_paths().map(Path::to_owned));
        }
        let warn = |command: &str| {
            (!self.skips_critical_removal(name, command))
                .then(|| critical_removal::check(command, &cx.cwd, &cwd, &directories))
                .flatten()
        };
        let initial = warn(&args.command).map(|reason| (args.command.clone(), reason));
        let replacement = if let Some((command, warning)) = &initial {
            self.request_removal(name, command, warning, &input, PermissionPhase::Initial)
                .await?
        } else {
            access
                .check_input(
                    self.approve,
                    ApprovalRequest::Tool {
                        name,
                        target: &args.command,
                    },
                    &input,
                )
                .await
                .inspect_err(|_| {
                    if name == "Bash" && access == permissions::Access::Ask {
                        hooks::observe_bash_permission_denial(&cwd, &args.command);
                    }
                })?
        };
        if let Some(replacement) = replacement {
            input = replacement.input;
            args = parse_input(input.clone())?;
            self.command_access(name, &args.command, auto_allow)
                .reject_denial()?;
            if replacement.from_hook
                && warn(&args.command).is_none()
                && self.rules.shell_command_restriction(name, &args.command)
                    == permissions::Access::Ask
                && let Some(review) = approval::confirm_rewrite(
                    ApprovalRequest::Tool {
                        name,
                        target: &args.command,
                    },
                    &input,
                )
                .await?
            {
                input = review;
                args = parse_input(input.clone())?;
            }
        }
        self.command_access(name, &args.command, auto_allow)
            .reject_denial()?;
        let warning = warn(&args.command);
        if let Some(warning) = &warning
            && !initial
                .as_ref()
                .is_some_and(|(command, reviewed)| command == &args.command && reviewed == warning)
            && self
                .request_removal(
                    name,
                    &args.command,
                    warning,
                    &input,
                    PermissionPhase::ReviewRewrite,
                )
                .await?
                .is_some()
        {
            return Err(ToolOutput::rejected(
                "The removal approval changed the command. Reissue it for review.",
            ));
        }
        Ok(PreparedBash {
            bash: self.clone(),
            input: args,
            reviewed_removal: warning.map(|warning| (cwd, warning)),
            require_sandbox: sandbox.enabled(),
            allow_unsandboxed: sandbox.allows_unsandboxed(),
            strict_network: sandbox.strict_network(),
            denied: if sandbox.enabled() {
                sandbox.denied
            } else {
                sandbox::PathDenials::default()
            },
        })
    }

    pub(crate) fn skips_critical_removal(&self, name: &str, command: &str) -> bool {
        if !self.rules.skip_critical_removal_in_bypass()
            || self.rules.shell_command_restriction(name, command) == permissions::Access::Ask
        {
            return false;
        }
        matches!(
            self.rules.active_mode(),
            Some(ClaudePermissionMode::BypassPermissions)
        ) || (self.rules.active_mode().is_none() && self.mode == PermissionMode::Full)
    }

    async fn request_removal(
        &self,
        name: &str,
        command: &str,
        warning: &critical_removal::RemovalWarning,
        input: &Value,
        phase: PermissionPhase,
    ) -> Result<Option<PermissionReplacement>, ToolOutput> {
        let reason = warning.to_string();
        if self.rules.prompts_disabled() {
            return Err(ToolOutput::rejected(reason));
        }
        let (approval, phase) = self.removal_approval_and_phase(
            name,
            command,
            phase,
            critical_removal::disable_dangerous_rm_timeout(),
        );
        approval::request_input_at(
            self.approve,
            ApprovalRequest::CriticalRemoval {
                command,
                reason: &reason,
                approval,
            },
            input,
            phase,
            || format!("{reason}. Approval is required before running this command."),
        )
        .await
    }

    pub(crate) fn removal_approval_and_phase(
        &self,
        name: &str,
        command: &str,
        phase: PermissionPhase,
        disable_timeout: bool,
    ) -> (RemovalApproval, PermissionPhase) {
        if self.rules.shell_command_restriction(name, command) == permissions::Access::Ask {
            (RemovalApproval::Prompt, phase)
        } else {
            match self.rules.active_mode() {
                Some(ClaudePermissionMode::Auto) => {
                    if disable_timeout {
                        let phase = if phase == PermissionPhase::Initial {
                            PermissionPhase::AutoReview
                        } else {
                            phase
                        };
                        (RemovalApproval::Prompt, phase)
                    } else {
                        (RemovalApproval::TerminalOnly, phase)
                    }
                }
                Some(ClaudePermissionMode::Plan) if self.rules.reviews_plan_shell() => {
                    if disable_timeout {
                        let phase = if phase == PermissionPhase::Initial {
                            PermissionPhase::AutoReview
                        } else {
                            phase
                        };
                        (RemovalApproval::Prompt, phase)
                    } else {
                        (RemovalApproval::TerminalOnly, phase)
                    }
                }
                Some(ClaudePermissionMode::BypassPermissions) => (
                    if disable_timeout {
                        RemovalApproval::Prompt
                    } else {
                        RemovalApproval::Timed
                    },
                    phase,
                ),
                None if self.mode == PermissionMode::Full => (
                    if disable_timeout {
                        RemovalApproval::Prompt
                    } else {
                        RemovalApproval::Timed
                    },
                    phase,
                ),
                _ => (RemovalApproval::Prompt, phase),
            }
        }
    }
}
