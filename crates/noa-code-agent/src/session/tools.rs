use std::io;

use noa_code_core::{
    ApprovedPlan, Block, MAX_PLAN_BYTES, Message, PlanUpdate, Role, ToolOutput, ToolResultPart,
};
use serde_json::{Value, json};

use super::{decode_parts, encode_parts, invalid, take_field};

pub(super) struct ToolBatch(Vec<(String, CallState)>, bool);

enum CallState {
    Queued,
    Deferred,
    Dispatched,
    Finished(ToolOutput),
}

impl ToolBatch {
    pub(super) fn new(message: &Message) -> io::Result<Self> {
        let calls: Vec<_> = message
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::ToolCall { id, .. } => Some((id.clone(), CallState::Queued)),
                _ => None,
            })
            .collect();
        if message.role != Role::Assistant || calls.is_empty() {
            return Err(invalid("session tool batch requires assistant tool calls"));
        }
        let exit_plan = message
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::ToolCall { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .eq(["ExitPlanMode"]);
        Ok(Self(calls, exit_plan))
    }

    pub(super) fn dispatch(&mut self, value: &Value) -> io::Result<()> {
        let indices = value
            .as_array()
            .filter(|indices| !indices.is_empty())
            .ok_or_else(|| invalid("invalid session tool dispatch"))?;
        for index in indices {
            let state = self.state(index)?;
            if !matches!(state, CallState::Queued | CallState::Deferred) {
                return Err(invalid("duplicate session tool dispatch"));
            }
            *state = CallState::Dispatched;
        }
        Ok(())
    }

    pub(super) fn defer(&mut self) -> io::Result<()> {
        let [(_, state @ (CallState::Queued | CallState::Deferred))] = self.0.as_mut_slice() else {
            return Err(invalid(
                "only a single undispatched tool call can be deferred",
            ));
        };
        *state = CallState::Deferred;
        Ok(())
    }

    pub(super) fn finish(
        &mut self,
        value: &mut Value,
        draft: Option<&str>,
    ) -> io::Result<Option<PlanUpdate>> {
        let exit_plan = self.1;
        let state = self.state(&value["index"])?;
        if !matches!(state, CallState::Dispatched) {
            return Err(invalid("session tool result requires a dispatch"));
        }
        let mut update = value
            .get_mut("plan_update")
            .map(decode_plan_update)
            .transpose()?;
        let content: String = take_field(value, "content")?;
        let error = value["error"]
            .as_bool()
            .ok_or_else(|| invalid("missing session tool result status"))?;
        let approves = exit_plan && !error;
        let mode = match &update {
            Some(PlanUpdate::Mode(mode)) if approves && mode != "plan" => Some(mode.as_str()),
            _ => None,
        };
        let approved = if let Some(value) = value.get("approved_plan") {
            Some(
                value
                    .as_str()
                    .filter(|text| {
                        mode.is_some() && !text.trim().is_empty() && text.len() <= MAX_PLAN_BYTES
                    })
                    .ok_or_else(|| invalid("invalid approved plan"))?,
            )
        } else {
            mode.zip(draft.filter(|text| !text.trim().is_empty()))
                .filter(|(mode, draft)| {
                    content
                        .strip_prefix(&format!(
                            "The user approved this plan. Continue in {mode} mode and implement the approved plan.\n\n",
                        ))
                        .and_then(|text| text.strip_prefix(draft))
                        .is_some_and(|suffix| {
                            suffix.is_empty()
                                || suffix.starts_with("\n\n<pre_tool_use_context>")
                                || suffix.starts_with("\n\n<post_tool_use_context>")
                        })
                })
                .map(|(_, draft)| draft)
        };
        if let Some((mode, text)) = mode.zip(approved) {
            update = Some(PlanUpdate::Approved(Box::new(ApprovedPlan {
                text: text.to_owned(),
                permission_mode: mode.to_owned(),
            })));
        }
        let mut output = if error {
            ToolOutput::error(content)
        } else {
            ToolOutput::ok(content)
        };
        output.parts = decode_parts(value)?.into_boxed_slice();
        *state = CallState::Finished(output);
        Ok(update)
    }

    fn state(&mut self, index: &Value) -> io::Result<&mut CallState> {
        index
            .as_u64()
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| self.0.get_mut(index))
            .map(|(_, state)| state)
            .ok_or_else(|| invalid("invalid session tool call index"))
    }

    pub(super) fn dispatched(&self, index: usize) -> bool {
        matches!(self.0.get(index), Some((_, CallState::Dispatched)))
    }

    pub(super) fn into_results(self) -> Message {
        let blocks = self
            .0
            .into_iter()
            .map(|(call_id, state)| {
                let output = match state {
                    CallState::Queued => ToolOutput::error("Tool call was not started."),
                    CallState::Deferred => ToolOutput::error(crate::DEFERRED_TOOL_SKIPPED),
                    CallState::Dispatched => ToolOutput::error(crate::UNKNOWN_TOOL_OUTCOME),
                    CallState::Finished(output) => output,
                };
                output.into_block(call_id)
            })
            .collect();
        Message {
            role: Role::User,
            blocks,
        }
    }
}

pub(super) fn dispatch_record(indices: &[usize]) -> Value {
    json!({"tool_dispatch":indices})
}

pub(super) fn result_record(
    index: usize,
    content: &str,
    is_error: bool,
    update: Option<&PlanUpdate>,
    parts: &[ToolResultPart],
    classifier_context: Option<&str>,
) -> Value {
    let mut record = json!({"tool_result":{"index":index, "content":content, "error":is_error}});
    encode_parts(&mut record["tool_result"], parts);
    if let Some(text) = classifier_context {
        record["tool_result"]["classifier_context"] = json!(text);
    }
    let update = match update {
        Some(PlanUpdate::Draft(draft)) => json!({"draft": draft}),
        Some(PlanUpdate::Mode(mode)) => json!({"mode": mode}),
        Some(PlanUpdate::Approved(plan)) => {
            record["tool_result"]["approved_plan"] = json!(plan.text);
            json!({"mode": plan.permission_mode})
        }
        _ => return record,
    };
    record["tool_result"]["plan_update"] = update;
    record
}

fn decode_plan_update(value: &mut Value) -> io::Result<PlanUpdate> {
    if value.as_object().is_none_or(|fields| fields.len() != 1) {
        return Err(invalid("invalid plan update"));
    }
    if value.get("draft").is_some() {
        let draft: String = take_field(value, "draft")?;
        if draft.len() > MAX_PLAN_BYTES {
            return Err(invalid("plan draft exceeds 64 KiB"));
        }
        Ok(PlanUpdate::Draft(draft))
    } else {
        Ok(PlanUpdate::Mode(take_field(value, "mode")?))
    }
}

pub(super) fn results_complete_record() -> Value {
    json!({"tool_results_complete":true})
}
