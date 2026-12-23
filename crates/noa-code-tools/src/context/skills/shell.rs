use std::future::{Future, poll_fn};
use std::io::{self, ErrorKind};
use std::ops::Range;
use std::pin::Pin;
use std::task::Poll;

use crate::context::SkillContent;
use crate::permissions::{Access, skill_exit_one_is_success};
use crate::{Bash, ClaudePermissionMode, SkillPermissions};
use noa_code_core::{Tool, ToolContext};

use super::EFFORT_PLACEHOLDER;

pub struct SkillShell {
    pub(in crate::context) template: SkillContent,
    pub(super) commands: Vec<(Range<usize>, String)>,
    pub(super) name: String,
    pub(super) explicit_fork_agent: bool,
}

pub struct SkillShellInput<'a> {
    pub name: &'a str,
    pub source: &'a str,
    pub command: &'a str,
    pub invoked_by: &'a str,
}

pub enum SkillShellDecision {
    Run,
    Skip(String),
    Stop(String),
}

#[async_trait::async_trait]
pub trait SkillShellGuard: Send + Sync {
    async fn check(&self, input: SkillShellInput<'_>) -> SkillShellDecision;
}

impl SkillShell {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub(in crate::context) fn is_fork(&self) -> bool {
        matches!(self.template, SkillContent::Fork(_))
    }

    pub fn permissions(&self) -> &SkillPermissions {
        self.template.permissions()
    }

    pub(in crate::context) fn substitute_effort(&mut self, effort: &str) {
        let body = match &mut self.template {
            SkillContent::Inline { body, .. } => body,
            SkillContent::Fork(skill) => &mut skill.body,
            SkillContent::Shell(_) => unreachable!("unexpanded skill template"),
        };
        let mut rendered = String::with_capacity(body.len());
        let mut previous = 0;
        for (range, command) in &mut self.commands {
            rendered.push_str(&body[previous..range.start].replace(EFFORT_PLACEHOLDER, effort));
            let start = rendered.len();
            rendered.push_str(&body[range.clone()].replace(EFFORT_PLACEHOLDER, effort));
            previous = range.end;
            *range = start..rendered.len();
            *command = command.replace(EFFORT_PLACEHOLDER, effort);
        }
        rendered.push_str(&body[previous..].replace(EFFORT_PLACEHOLDER, effort));
        *body = rendered;
    }

    pub async fn render(
        self,
        bash: Option<&Bash>,
        disabled: bool,
        cx: &ToolContext,
        guard: Option<&dyn SkillShellGuard>,
        (source, invoked_by): (&str, &str),
    ) -> io::Result<SkillContent> {
        let Self {
            mut template,
            commands,
            name,
            explicit_fork_agent,
        } = self;
        let (body, permissions) = match &mut template {
            SkillContent::Inline {
                body, permissions, ..
            } => (body, permissions),
            SkillContent::Fork(skill) => (&mut skill.body, &mut skill.permissions),
            SkillContent::Shell(_) => unreachable!("unexpanded skill template"),
        };
        if disabled {
            for (range, _) in commands.into_iter().rev() {
                body.replace_range(range, "[shell command execution disabled by policy]");
            }
            return Ok(template);
        }
        let check_permission = |pattern: &str, command: &str| {
            command_permission(bash, cx, permissions, explicit_fork_agent, pattern, command)
        };
        let checks = commands
            .iter()
            .map(|(range, command)| check_permission(&body[range.clone()], command))
            .collect::<io::Result<Vec<_>>>()?;
        let mut decisions = Vec::with_capacity(commands.len());
        for ((_, command), approved) in commands.iter().zip(checks) {
            if approved.is_none() {
                decisions.push(None);
                continue;
            }
            let decision = match guard {
                Some(guard) => {
                    guard
                        .check(SkillShellInput {
                            name: &name,
                            source,
                            command,
                            invoked_by,
                        })
                        .await
                }
                None => SkillShellDecision::Run,
            };
            if let SkillShellDecision::Stop(reason) = decision {
                return Err(io::Error::other(format!(
                    "Operation stopped by hook: {reason}"
                )));
            }
            decisions.push(Some(decision));
        }
        let mut results = Vec::with_capacity(commands.len());
        let mut pending = Vec::new();
        for ((range, command), decision) in commands.into_iter().zip(decisions) {
            let rendered = match decision {
                None => deferred_command(&command),
                Some(SkillShellDecision::Skip(reason)) => {
                    format!("[not run: blocked by hook: {reason}]")
                }
                Some(SkillShellDecision::Run) => {
                    let pattern = &body[range.clone()];
                    let Some(bash) = check_permission(pattern, &command)? else {
                        results.push((range, deferred_command(&command)));
                        continue;
                    };
                    pending.push((
                        range,
                        Box::pin(run_shell_command(bash, cx, pattern, command)),
                    ));
                    continue;
                }
                Some(SkillShellDecision::Stop(_)) => {
                    unreachable!("all skill commands were checked before execution")
                }
            };
            results.push((range, rendered));
        }
        run_pending(pending, &mut results).await?;
        results.sort_unstable_by_key(|(range, _)| range.start);
        for (range, rendered) in results.into_iter().rev() {
            body.replace_range(range, &rendered);
        }
        Ok(template)
    }
}

fn command_permission<'a>(
    bash: Option<&'a Bash>,
    cx: &ToolContext,
    permissions: &SkillPermissions,
    explicit_fork_agent: bool,
    pattern: &str,
    command: &str,
) -> io::Result<Option<&'a Bash>> {
    let reason = match bash.filter(|bash| bash.available()) {
        None => "Permission to use Bash has been denied.".into(),
        Some(bash) => match bash.skill_command_access(command, cx, permissions) {
            Access::Allow => return Ok(Some(bash)),
            Access::Deny => {
                format!("Permission to use Bash with command {command} has been denied.")
            }
            Access::Ask | Access::Review
                if !explicit_fork_agent
                    && bash.rules.active_mode() == Some(ClaudePermissionMode::Auto) =>
            {
                return Ok(None);
            }
            Access::Ask | Access::Review => {
                "Claude requested permissions to use Bash, but you haven't granted it yet.".into()
            }
        },
    };
    Err(io::Error::new(
        ErrorKind::PermissionDenied,
        format!("Shell command permission check failed for pattern \"{pattern}\": {reason}"),
    ))
}

async fn run_pending<F: Future<Output = io::Result<String>>>(
    mut pending: Vec<(Range<usize>, Pin<Box<F>>)>,
    results: &mut Vec<(Range<usize>, String)>,
) -> io::Result<()> {
    poll_fn(|task| {
        let mut index = 0;
        while index < pending.len() {
            match pending[index].1.as_mut().poll(task) {
                Poll::Ready(Ok(rendered)) => {
                    let (range, _) = pending.swap_remove(index);
                    results.push((range, rendered));
                }
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => index += 1,
            }
        }
        if pending.is_empty() {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    })
    .await
}

async fn run_shell_command(
    bash: &Bash,
    cx: &ToolContext,
    pattern: &str,
    command: String,
) -> io::Result<String> {
    let output = bash.execute_skill_command(&command, cx).await;
    let exit = output
        .content
        .strip_prefix("exit: ")
        .and_then(|status| status.split_once('\n'));
    let text = exit
        .map_or(output.content.as_str(), |(_, text)| text)
        .trim_end();
    if output.is_error
        && !(exit.is_some_and(|(code, _)| code == "1") && skill_exit_one_is_success(&command))
    {
        let stderr = if text.is_empty() { "" } else { "[stderr]\n" };
        return Err(io::Error::other(format!(
            "Shell command failed for pattern \"{pattern}\": {stderr}{text}"
        )));
    }
    Ok(if text.is_empty() {
        "(Bash completed with no output)"
    } else {
        text
    }
    .into())
}

pub(super) fn deferred_command(command: &str) -> String {
    format!("[run this first, exactly as written, and use its output: `{command}`]")
}
