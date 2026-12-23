use std::sync::Arc;

use noa_code_agent::{Interrupt, ToolInvocation, ToolPreparation};
use noa_code_core::ToolSpec;
use noa_code_tools::{AskUserQuestion, hooks};
use serde_json::Value;

use super::output::event;
use super::permission::{AskOptions, PermissionApproval};
use super::tool_dispatch::{ToolHookAnswer, ToolHookSource};
use super::tool_hooks::ToolHooks;
use super::tool_input::harness_tool_input;
use super::{PRE_TOOL, ToolEvent};
use crate::print_output::canonical_tool;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Decision {
    Default,
    Allow,
    Ask,
    Defer,
    Deny,
}

impl ToolHooks {
    pub(super) async fn prepare_call(
        &self,
        call: ToolInvocation<'_>,
        interrupt: Option<&Interrupt>,
    ) -> ToolPreparation {
        let session = &self.session;
        if !session.rules.permits_tool(&call.spec.name) {
            return ToolPreparation {
                rejection: Some("denied by Claude Code settings".into()),
                ..ToolPreparation::default()
            };
        }
        let name = canonical_tool(&call.spec.name);
        let question = call.spec.name == AskUserQuestion::NAME;
        let question_input = if question {
            match AskUserQuestion::question_input(call.input.clone()) {
                Ok(input) => Some(input),
                Err(error) => {
                    return ToolPreparation {
                        rejection: Some(error.into()),
                        ..ToolPreparation::default()
                    };
                }
            }
        } else {
            None
        };
        let call = ToolInvocation {
            input: question_input.as_ref().unwrap_or(call.input),
            ..call
        };
        let input = self.tool_input(PRE_TOOL, &call);
        let answers = self
            .invoke_tool_hooks(ToolEvent::Before, &call, &input, interrupt)
            .await;
        let mut preparation = ToolPreparation::default();
        let answers = match answers {
            Ok(Some(answers)) => answers,
            Ok(None) => return preparation,
            Err(_) => {
                preparation.rejection = Some("PreToolUse hook failed before the tool ran".into());
                return preparation;
            }
        };
        let PreToolVerdict {
            mut reason,
            mut decision,
            hook_label,
            failure,
            mut updated,
        } = fold_pre_tool_answers(answers, &mut preparation);
        preparation.rejection = match decision {
            Decision::Deny => Some(
                reason
                    .take()
                    .unwrap_or_else(|| "Tool use denied by PreToolUse hook".into()),
            ),
            _ => failure,
        };
        if preparation.rejection.is_some() {
            return preparation;
        }
        if decision == Decision::Defer {
            if self.session.print && self.agent_id.is_none() && call.batch_size == 1 {
                preparation.deferred = true;
                return preparation;
            }
            let explanation = if self.agent_id.is_some() {
                "PreToolUse defer was ignored inside a subagent."
            } else if !self.session.print {
                "PreToolUse defer was ignored in an interactive session."
            } else {
                "PreToolUse defer was ignored because several tools were called together."
            };
            preparation
                .notices
                .push(event("warning", explanation.into()));
            decision = Decision::Default;
            updated = None;
        }
        if question {
            match self
                .prepare_question(call, decision, reason, hook_label, updated, interrupt)
                .await
            {
                Ok((input, updates)) => {
                    preparation.input = Some(input);
                    preparation.approved = true;
                    preparation.permission_updates = updates;
                }
                Err(error) => preparation.rejection = Some(error),
            }
            return preparation;
        }
        if let Some(replacement) = updated {
            let replacement = harness_tool_input(name, replacement, &session.cwd);
            if hooks::valid_tool_input(&call.spec.input_schema, &replacement) {
                preparation.input = Some(replacement);
            } else {
                preparation.rejection = Some(format!(
                    "{PRE_TOOL} hook returned updatedInput that failed schema validation for {name}"
                ));
                return preparation;
            }
        }
        if decision == Decision::Ask && !self.hosts_plan_review(&call.spec.name) {
            let args = preparation.input.as_ref().unwrap_or(call.input);
            let approval = self
                .ask(
                    &call.spec.name,
                    call.id,
                    args,
                    AskOptions {
                        reason,
                        hook_label,
                        ..AskOptions::default()
                    },
                    interrupt,
                )
                .await;
            apply_approval(&mut preparation, approval, call.spec, name);
        } else {
            preparation.approved = decision == Decision::Allow;
        }
        preparation
    }

    async fn prepare_question(
        &self,
        call: ToolInvocation<'_>,
        decision: Decision,
        reason: Option<String>,
        hook_label: Option<Arc<str>>,
        updated: Option<Value>,
        interrupt: Option<&Interrupt>,
    ) -> Result<(Value, Vec<Value>), String> {
        if decision == Decision::Allow
            && !self.session.rules.question_requires_permission_prompt()
            && let Some(input) = updated
                .as_ref()
                .filter(|input| AskUserQuestion::has_answer(input))
        {
            return AskUserQuestion::accepted_answer(call.input, input.clone())
                .map(|answer| (answer, Vec::new()))
                .map_err(str::to_owned);
        }
        let questions =
            AskUserQuestion::question_input(updated.unwrap_or_else(|| call.input.clone()))
                .map_err(str::to_owned)?;
        let approval = self
            .ask(
                AskUserQuestion::NAME,
                call.id,
                &questions,
                AskOptions {
                    reason: reason.filter(|_| decision == Decision::Ask),
                    hook_label,
                    ..AskOptions::default()
                },
                interrupt,
            )
            .await?;
        let answer = approval
            .replacement
            .ok_or("SDK permission callback did not return the user's answers")?;
        AskUserQuestion::accepted_answer(&questions, answer)
            .map(|answer| (answer, approval.updates))
            .map_err(str::to_owned)
    }
}

struct PreToolVerdict {
    reason: Option<String>,
    decision: Decision,
    hook_label: Option<Arc<str>>,
    failure: Option<String>,
    updated: Option<Value>,
}

fn fold_pre_tool_answers(
    answers: Vec<ToolHookAnswer>,
    preparation: &mut ToolPreparation,
) -> PreToolVerdict {
    let mut reason = None;
    let mut decision = Decision::Default;
    let mut hook_label = None;
    let mut failure = None;
    let mut updated = None;
    for answer in answers {
        match answer {
            ToolHookAnswer::Output(
                mut output,
                ToolHookSource {
                    bash_only, label, ..
                },
            ) if output["async"] != true => {
                let specific = &mut output["hookSpecificOutput"];
                let (mut choice, explanation) =
                    if let Some(choice) = specific["permissionDecision"].as_str() {
                        let choice = match choice {
                            "allow" => Decision::Allow,
                            "ask" => Decision::Ask,
                            "defer" => Decision::Defer,
                            "deny" => Decision::Deny,
                            _ => unreachable!("validated permission decision"),
                        };
                        (
                            choice,
                            specific["permissionDecisionReason"]
                                .as_str()
                                .map(str::to_owned),
                        )
                    } else {
                        let choice = match output["decision"].as_str() {
                            Some("approve") => Decision::Allow,
                            Some("block") => Decision::Deny,
                            _ => Decision::Default,
                        };
                        (choice, output["reason"].as_str().map(str::to_owned))
                    };
                if bash_only && choice == Decision::Allow {
                    choice = Decision::Default;
                }
                if choice != Decision::Defer
                    && !bash_only
                    && let Some(replacement) = output["hookSpecificOutput"].get_mut("updatedInput")
                {
                    updated = Some(replacement.take());
                }
                if output["continue"] == false {
                    preparation.stop_after.get_or_insert_with(|| {
                        output["stopReason"]
                            .as_str()
                            .unwrap_or("PreToolUse requested a stop")
                            .to_owned()
                    });
                }
                if choice > decision {
                    decision = choice;
                    reason = explanation;
                    hook_label = if choice == Decision::Ask { label } else { None };
                }
                if let Some(context) = output["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .filter(|context| !context.is_empty())
                {
                    preparation.context.push(context.to_owned());
                }
                if let Some(message) = output["systemMessage"].as_str().filter(|s| !s.is_empty()) {
                    preparation
                        .notices
                        .push(event("notice", format!("{PRE_TOOL} says: {message}")));
                }
            }
            ToolHookAnswer::Output(_, _) => (),
            ToolHookAnswer::Warning { notice, block } => {
                failure = failure.or(block);
                preparation.notices.push(notice);
            }
        }
    }
    PreToolVerdict {
        reason,
        decision,
        hook_label,
        failure,
        updated,
    }
}

fn apply_approval(
    preparation: &mut ToolPreparation,
    approval: Result<PermissionApproval, String>,
    spec: &ToolSpec,
    name: &str,
) {
    match approval {
        Ok(PermissionApproval {
            replacement: Some(replacement),
            ..
        }) if !hooks::valid_tool_input(&spec.input_schema, &replacement) => {
            preparation.rejection = Some(format!(
                "SDK permission callback returned updatedInput that failed schema validation for {name}"
            ));
        }
        Ok(approval) => {
            preparation.approved = true;
            preparation.review_after_hook = approval.from_hook && approval.replacement.is_some();
            preparation.host_approved = !preparation.review_after_hook;
            preparation.permission_updates = approval.updates;
            if approval.replacement.is_some() {
                preparation.input = approval.replacement;
            }
        }
        Err(reason) => preparation.rejection = Some(reason),
    }
}
