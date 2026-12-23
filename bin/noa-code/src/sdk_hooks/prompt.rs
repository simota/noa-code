use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::Interrupt;
use serde_json::{Value, json};

use super::callback::{Answer, Callback, invoke_callbacks};
use super::concurrent::until_interrupted;
use super::output::{configured_hook_output, event, hook_context, nonempty_string};
use super::registration::Hooks;
use super::{PROMPT, PROMPT_EXPANSION};
use crate::configured_hooks::ConfiguredHook;
use crate::managed_sessions::random_session_id;
use crate::mcp;
use crate::mcp::sdk::Host;
use crate::settings::DirectorySettings;

#[derive(Default)]
pub(crate) struct Check {
    pub(crate) context: Vec<String>,
    pub(crate) events: Vec<Value>,
    pub(crate) stop: Option<Stop>,
    pub(crate) title: Option<String>,
}

pub(crate) struct Stop {
    pub(crate) report: String,
    pub(crate) keep_prompt: bool,
    pub(crate) interrupted: bool,
}

pub(crate) struct PromptChecks<'a> {
    pub(crate) directories: &'a DirectorySettings,
    pub(crate) skills: &'a noa_code_tools::ContextFiles,
    pub(crate) mcp: &'a mcp::Connections,
    pub(crate) cwd: &'a Path,
    pub(crate) interactive: bool,
    pub(crate) slash_commands: bool,
}

impl PromptChecks<'_> {
    pub(crate) async fn prepare(
        &self,
        hooks: &Hooks,
        host: Option<&Host>,
        task: &mut crate::tui::Task,
        mut input: Value,
        interrupt: Option<&Interrupt>,
    ) -> io::Result<Check> {
        let mods = self.directories.mods();
        if mods.handles("prompt.submit") {
            match mods.submit_prompt(&task.text).await {
                crate::mods::Submitted::Kept(text) => task.text = text,
                crate::mods::Submitted::Dropped(reason) => {
                    let report = format!("Prompt dropped by a mod: {reason}");
                    let mut notice = event("warning", report.clone());
                    notice["prevent_continuation"] = json!(true);
                    return Ok(Check {
                        events: vec![notice],
                        stop: Some(Stop {
                            report,
                            keep_prompt: false,
                            interrupted: false,
                        }),
                        ..Check::default()
                    });
                }
            }
        }
        let terminal = (self.cwd, self.interactive);
        input["prompt"] = json!(task.text);
        input["prompt_id"] = json!(task.hook_prompt_id()?);
        input["hook_event_name"] = json!(PROMPT);
        let mut checked = if !hooks.prompt.is_empty() || self.directories.has_turn_hooks(PROMPT) {
            hooks
                .check_prompt_event(
                    host,
                    self.directories,
                    terminal,
                    (PROMPT, &input),
                    interrupt,
                )
                .await?
        } else {
            Check::default()
        };
        if checked.stop.is_some() {
            return Ok(checked);
        }
        let direct = self.slash_commands && task.scheduled.is_none();
        let resolved = if direct {
            let local_skill = task.has_expanded_skill()
                || crate::tui::skill_command(&task.text)
                    .is_some_and(|(name, _)| self.skills.user_skill(name));
            let resolve = self.mcp.resolve_prompt(task, local_skill);
            let Some(result) = until_interrupted(interrupt, resolve).await else {
                checked.stop = Some(interrupted_prompt());
                return Ok(checked);
            };
            result.map_err(|error| io::Error::other(format!("Cannot load MCP prompt: {error}")))?
        } else {
            None
        };
        if direct
            && (!hooks.prompt_expansion.is_empty()
                || self.directories.has_turn_hooks(PROMPT_EXPANSION))
        {
            self.check_expansions(
                (hooks, host),
                task,
                &mut input,
                resolved.as_ref(),
                interrupt,
                &mut checked,
            )
            .await?;
            if checked.stop.is_some() {
                return Ok(checked);
            }
        }
        task.apply_project_skill(self.skills)
            .map_err(|error| io::Error::other(format!("cannot load skill: {error}")))?;
        if let Some(prompt) = resolved {
            let expand = prompt.expand(task);
            let Some(result) = until_interrupted(interrupt, expand).await else {
                checked.stop = Some(interrupted_prompt());
                return Ok(checked);
            };
            result.map_err(|error| io::Error::other(format!("Cannot load MCP prompt: {error}")))?;
        }
        Ok(checked)
    }

    async fn check_expansions(
        &self,
        (hooks, host): (&Hooks, Option<&Host>),
        task: &mut crate::tui::Task,
        input: &mut Value,
        resolved: Option<&mcp::ResolvedPrompt>,
        interrupt: Option<&Interrupt>,
        checked: &mut Check,
    ) -> io::Result<()> {
        let terminal = (self.cwd, self.interactive);
        if resolved.is_none() && task.may_stack_skills() {
            task.apply_project_skill(self.skills)
                .map_err(|error| io::Error::other(format!("cannot load skill: {error}")))?;
        }
        let mut stacked = task
            .stacked_skill_invocations()
            .filter(|_| resolved.is_none())
            .peekable();
        let is_stacked = stacked.peek().is_some();
        let single = if let Some(mcp) = resolved {
            Some((
                mcp.kind(),
                mcp.command.as_str(),
                mcp.arguments.as_str(),
                "mcp",
            ))
        } else if is_stacked {
            None
        } else if let Some((name, args)) = task.builtin_prompt_command() {
            Some(("slash_command", name, args, "builtin"))
        } else {
            crate::tui::skill_command(&task.text).and_then(|(name, args)| {
                self.skills
                    .user_skill_source(name)
                    .map(|source| ("slash_command", name, args, source))
            })
        };
        let mut skipped = Vec::new();
        for (index, (kind, command, args, source)) in single
            .into_iter()
            .chain(stacked.map(|(name, args)| {
                let source = self
                    .skills
                    .user_skill_source(name)
                    .unwrap_or("projectSettings");
                ("slash_command", name, args, source)
            }))
            .enumerate()
        {
            input["hook_event_name"] = json!(PROMPT_EXPANSION);
            input["expansion_type"] = json!(kind);
            input["command_name"] = json!(command);
            input["command_args"] = json!(args);
            input["command_source"] = json!(source);
            if is_stacked {
                input["prompt"] = if args.is_empty() {
                    json!(format!("/{command}"))
                } else {
                    json!(format!("/{command} {args}"))
                };
            }
            let expansion = hooks
                .check_prompt_event(
                    host,
                    self.directories,
                    terminal,
                    (PROMPT_EXPANSION, input),
                    interrupt,
                )
                .await?;
            if let Some(stop) = expansion.stop {
                if is_stacked && index > 0 && !stop.interrupted {
                    checked.events.extend(
                        expansion
                            .events
                            .into_iter()
                            .filter(|event| event["prevent_continuation"] != true),
                    );
                    checked.events.push(event(
                        "warning",
                        format!("Stacked skill /{command} blocked by {PROMPT_EXPANSION} hook"),
                    ));
                    skipped.push(index);
                    continue;
                }
                checked.events.extend(expansion.events);
                checked.stop = Some(stop);
                break;
            }
            checked.events.extend(expansion.events);
            checked.context.extend(expansion.context);
        }
        if checked.stop.is_some() {
            task.discard_skill_expansions();
            return Ok(());
        }
        if !skipped.is_empty() {
            task.skip_stacked_skills(&skipped);
        }
        Ok(())
    }
}

pub(crate) fn interrupted_prompt() -> Stop {
    Stop {
        report: "prompt_check: the turn was stopped before its prompt was checked".into(),
        keep_prompt: false,
        interrupted: true,
    }
}

enum PromptAnswer<'a> {
    Callback(&'a Callback, Answer),
    Configured(ConfiguredHook, io::Result<Value>),
}

impl Hooks {
    async fn check_prompt_event(
        &self,
        host: Option<&Host>,
        directories: &DirectorySettings,
        terminal: (&Path, bool),
        event: (&'static str, &Value),
        interrupt: Option<&Interrupt>,
    ) -> io::Result<Check> {
        let (event_name, input) = event;
        let matcher = input["command_name"].as_str().unwrap_or_default();
        let (cwd, interactive) = terminal;
        let callbacks = async {
            if let Some(host) = host.filter(|_| !directories.hooks_disabled()) {
                let (callbacks, tool_use_id) = if event_name == PROMPT {
                    (&self.prompt, Some(random_session_id()?))
                } else {
                    (&self.prompt_expansion, None)
                };
                invoke_callbacks(
                    callbacks
                        .iter()
                        .filter(|callback| callback.matches(matcher)),
                    host,
                    input,
                    tool_use_id.as_deref(),
                    interrupt,
                )
                .await
            } else {
                Ok(Some(Vec::new()))
            }
        };
        let commands = async {
            let encoded: Arc<str> = format!("{input}\n").into();
            futures_util::future::join_all(directories.turn_hooks(event_name, matcher).map(
                |hook| {
                    let encoded = encoded.clone();
                    async move {
                        configured_hook_output(cwd, interactive, &hook, encoded, event_name)
                            .await
                            .map(|output| PromptAnswer::Configured(hook, output))
                    }
                },
            ))
            .await
        };
        let (commands, callbacks) = tokio::join!(until_interrupted(interrupt, commands), callbacks);
        let (Some(commands), Some(callbacks)) = (commands, callbacks?) else {
            return Ok(Check {
                stop: Some(interrupted_prompt()),
                ..Check::default()
            });
        };

        let answers = commands.into_iter().flatten().chain(
            callbacks
                .into_iter()
                .map(|(callback, answer)| PromptAnswer::Callback(callback, answer)),
        );
        Ok(Self::resolve(
            event_name,
            input["prompt"].as_str().expect("submitted prompt"),
            answers,
        ))
    }

    fn resolve<'a>(
        event_name: &str,
        prompt: &str,
        answers: impl Iterator<Item = PromptAnswer<'a>>,
    ) -> Check {
        let mut check = Check::default();
        let mut notices = Vec::new();
        let mut verdicts = PromptVerdicts::default();
        for answer in answers {
            match answer {
                PromptAnswer::Callback(_, Answer::Output(output))
                | PromptAnswer::Configured(_, Ok(output))
                    if output["async"] != true =>
                {
                    let specific = &output["hookSpecificOutput"];
                    if output["continue"] == false {
                        verdicts.stop.get_or_insert_with(|| {
                            output["stopReason"]
                                .as_str()
                                .unwrap_or("Hook requested stop")
                                .to_owned()
                        });
                    } else if output["decision"] == "block" {
                        let reason =
                            nonempty_string(&output["reason"]).unwrap_or("Blocked by hook");
                        verdicts.deny.get_or_insert_with(|| {
                            (
                                reason.to_owned(),
                                event_name != PROMPT || specific["suppressOriginalPrompt"] == true,
                            )
                        });
                    }
                    if let Some(message) = output["systemMessage"]
                        .as_str()
                        .filter(|text| !text.is_empty())
                    {
                        notices.push(event("notice", format!("{event_name} says: {message}")));
                    }
                    if let Some(context) = nonempty_string(&specific["additionalContext"]) {
                        check
                            .context
                            .push(hook_context(&format!("{event_name} hook context"), context));
                    }
                    if event_name == PROMPT
                        && let Some(title) = nonempty_string(&specific["sessionTitle"])
                    {
                        check.title.get_or_insert_with(|| title.to_owned());
                    }
                }
                PromptAnswer::Callback(_, Answer::Output(_))
                | PromptAnswer::Configured(_, Ok(_)) => {}
                PromptAnswer::Callback(callback, Answer::Failed) => {
                    let (notice, detail) = callback.failure(event_name);
                    if callback.block_on_failure {
                        verdicts.failed.get_or_insert((
                            "[callback]: failed; blocking because onFailure is \"block\""
                                .to_owned(),
                            detail,
                        ));
                    }
                    check.events.push(notice);
                }
                PromptAnswer::Callback(callback, Answer::TimedOut) => {
                    verdicts.timeout.get_or_insert(callback.timeout);
                }
                PromptAnswer::Configured(hook, Err(error)) => {
                    let detail = if error.kind() == io::ErrorKind::TimedOut {
                        format!(
                            "{} hook timed out after {}s; output discarded",
                            hook.kind(),
                            hook.timeout()
                                .unwrap_or(Duration::from_secs(if event_name == PROMPT {
                                    30
                                } else {
                                    600
                                }))
                                .as_secs()
                        )
                    } else {
                        format!("{} hook failed: {error}", hook.kind())
                    };
                    if hook.blocks_on_failure() {
                        verdicts.failed.get_or_insert((
                            format!(
                                "[{}]: failed; blocking because onFailure is \"block\"",
                                hook.kind()
                            ),
                            detail.clone(),
                        ));
                    }
                    check
                        .events
                        .push(event("warning", format!("{event_name} {detail}")));
                }
            }
        }
        verdicts.into_check(event_name, prompt, check, notices)
    }
}

#[derive(Default)]
struct PromptVerdicts {
    stop: Option<String>,
    deny: Option<(String, bool)>,
    failed: Option<(String, String)>,
    timeout: Option<Duration>,
}

impl PromptVerdicts {
    fn into_check(
        self,
        event_name: &str,
        prompt: &str,
        mut check: Check,
        mut notices: Vec<Value>,
    ) -> Check {
        let Self {
            stop,
            deny,
            failed,
            timeout,
        } = self;
        let blocked = format!("{event_name} operation blocked by hook:\n");
        let (report, outcome, keep_prompt) = if let Some((reason, suppress_prompt)) = deny {
            let mut report = format!("{blocked}{reason}");
            if !suppress_prompt {
                report.push_str(&format!("\n\nOriginal prompt: {prompt}"));
            }
            (
                report,
                json!({"kind":"blocked_by_hook","prompt_kept":false,"reason":reason}),
                false,
            )
        } else if let Some((reason, detail)) = failed {
            (
                format!("{blocked}{reason}\n{detail}"),
                json!({"kind":"no_verdict","prompt_kept":false,"no_verdict_kind":"hook_failed","reason":reason}),
                false,
            )
        } else if let Some(timeout) = timeout {
            (
                format!(
                    "{blocked}{event_name} hook callback timed out after {}ms",
                    timeout.as_millis()
                ),
                json!({"kind":"no_verdict","prompt_kept":false,"no_verdict_kind":"callback_timed_out"}),
                false,
            )
        } else if let Some(reason) = stop {
            (
                format!("Operation stopped by hook: {reason}"),
                json!({"kind":"stopped_by_hook","prompt_kept":true,"reason":reason}),
                true,
            )
        } else {
            check.events.append(&mut notices);
            return check;
        };
        let mut notice = event("warning", report.clone());
        notice["prevent_continuation"] = json!(true);
        if event_name == PROMPT {
            notice["prompt_submit_outcome"] = outcome;
        }
        check.events.push(notice);
        check.stop = Some(Stop {
            report,
            keep_prompt,
            interrupted: false,
        });
        check
    }
}
