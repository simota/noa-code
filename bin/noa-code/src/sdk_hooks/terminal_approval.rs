use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use noa_code_agent::Interrupt;
use noa_code_tools::{ApprovalRequest, AskUserQuestion, FileProposal};
use serde_json::{Value, json};
use tokio::sync::OwnedMutexGuard;

use super::permission::{AUTO_PROMPT_TIMEOUT, AskOptions, USER_DECLINED};
use super::tool_hooks::ToolHooks;
use crate::mcp;
use crate::tui::approval_choices;

pub(super) struct TerminalAsk<'a> {
    pub(super) tool: &'a str,
    pub(super) name: &'a str,
    pub(super) id: &'a str,
    pub(super) args: &'a Value,
    pub(super) input: &'a Value,
    pub(super) decision_reason: Option<&'a str>,
    pub(super) bash_command: Option<&'a str>,
    pub(super) switch_to_auto: &'a AtomicBool,
}

impl ToolHooks {
    pub(super) async fn ask_in_terminal(
        &self,
        prompt: TerminalAsk<'_>,
        options: &AskOptions<'_>,
        removal_timeouts: &mut Option<OwnedMutexGuard<u8>>,
        interrupt: Option<&Interrupt>,
    ) -> Result<(Value, bool), String> {
        let TerminalAsk {
            tool,
            name,
            id,
            args,
            input,
            decision_reason,
            bash_command,
            switch_to_auto,
        } = prompt;
        let mut previewed = None;
        if let Some(proposal) = noa_code_tools::file_proposal() {
            if self.ide_diffs
                && let Some(ide) = &self.ide
                && let Some(decision) = ide.review_diff(&proposal, &self.session.cwd).await
            {
                proposal.accept(decision?);
                return Ok((json!({"behavior":"allow"}), false));
            }
            if proposal.is_current(&self.session.rules, &self.session.cwd)
                && let Some(diff) = noa_code_tools::unified_hunks(&proposal.before, &proposal.after)
            {
                previewed = Some((proposal, diff));
            }
        }
        if tool == AskUserQuestion::NAME && self.session.approval_terminal && !self.session.print {
            let timeout = self.question_timeout.filter(|_| self.agent_id.is_none());
            let answer = crate::tui::questionnaire::ask(
                args,
                decision_reason,
                timeout,
                interrupt,
                &self.question_vim,
            )
            .await
            .map_err(|error| format!("Cannot read answers: {error}"))?
            .ok_or("The user dismissed the question.")?;
            return Ok((json!({"behavior":"allow","updatedInput":answer}), false));
        }
        let target = if let Some((proposal, _)) = &previewed {
            format!("{name} {}", proposal.path.display())
        } else {
            format!("{name} {input}")
        };
        let target = if let Some(reason) = decision_reason {
            format!("{reason}\n{target}")
        } else {
            target
        };
        let timed_out = options
            .countdown
            .map(|countdown| (countdown, Arc::default()));
        let request = options.blocked_path.map_or(
            ApprovalRequest::Tool {
                name: "tool call",
                target: &target,
            },
            ApprovalRequest::ProtectedPath,
        );
        let request = if let Some((target, remember)) = options.mcp_skill {
            ApprovalRequest::McpSkill { target, remember }
        } else if let Some((countdown, timed_out)) = &timed_out {
            ApprovalRequest::TimedTool {
                target: &target,
                timed_out,
                countdown: *countdown,
            }
        } else if let Some(command) =
            bash_command.filter(|command| self.offers_bash_auto_mode(command))
        {
            ApprovalRequest::BashWithAuto {
                command,
                switch_to_auto,
            }
        } else {
            request
        };
        let preview = previewed
            .as_ref()
            .map(|(proposal, diff)| approval_choices::EditPreview {
                action: name.to_owned(),
                path: proposal
                    .path
                    .strip_prefix(&self.session.cwd)
                    .unwrap_or(&proposal.path)
                    .to_string_lossy()
                    .into_owned(),
                diff: diff.clone(),
            });
        let ask = || {
            approval_choices::with_preview(preview, || {
                noa_code_tools::request_approval_result(self.session.approve, request)
            })
        };
        let relay = self.session.mcp.channel_relay().filter(|_| {
            self.agent_id.is_none()
                && self.session.approval_terminal
                && !self.session.print
                && !options.terminal_only
                && matches!(
                    request,
                    ApprovalRequest::Tool { .. } | ApprovalRequest::BashWithAuto { .. }
                )
        });
        let allowed = match relay {
            Some(relay) => mcp::channels::permission::with_prompt(relay.clone(), name, input, ask),
            None => ask(),
        }
        .map_err(|error| error.content)?;
        let answered = approval_choices::take_answered_without_comment();
        if allowed {
            if let Some((proposal, _)) = previewed {
                proposal.accept(proposal.after.clone());
            }
            return Ok((json!({"behavior":"allow"}), false));
        }
        let timed_out =
            timed_out.is_some_and(|(_, signal)| signal.load(std::sync::atomic::Ordering::Relaxed));
        Err(self.declined_in_terminal(
            id,
            previewed,
            options,
            (timed_out, answered),
            removal_timeouts,
        ))
    }

    fn declined_in_terminal(
        &self,
        id: &str,
        previewed: Option<(Arc<FileProposal>, String)>,
        options: &AskOptions<'_>,
        (timed_out, answered): (bool, bool),
        removal_timeouts: &mut Option<OwnedMutexGuard<u8>>,
    ) -> String {
        if timed_out {
            if let Some(timeouts) = removal_timeouts {
                **timeouts += 1;
                return format!(
                    "{}. The removal prompt timed out. Continue with commands that leave this path intact.",
                    self.no_prompt(options)
                );
            }
            return AUTO_PROMPT_TIMEOUT.into();
        }
        if let Some((proposal, diff)) = previewed {
            let path = proposal
                .path
                .strip_prefix(&self.session.cwd)
                .unwrap_or(&proposal.path);
            if !crate::tui::transcript::record_rejected_edit(id, path, &diff) {
                crate::tui::show_edit_diff(path, &diff, true);
            }
        }
        if approval_choices::denied_and_ending_turn() {
            return options.reason.as_ref().map_or_else(
                || "The user denied permission.".into(),
                |reason| format!("{reason}\nThe user denied permission."),
            );
        }
        if answered {
            return options.reason.as_ref().map_or_else(
                || USER_DECLINED.into(),
                |reason| format!("{reason}\n{USER_DECLINED}"),
            );
        }
        self.no_prompt(options)
    }
}
