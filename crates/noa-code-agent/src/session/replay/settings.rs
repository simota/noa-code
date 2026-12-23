use std::io::{self};
use std::sync::Arc;

use serde_json::Value;

use super::ReplayState;
use crate::session::{
    GoalEvaluation, RecalledPrompt, ScheduledRun, SessionWorktree, apply_directory_change,
    apply_instruction_refresh, decode_added_workspace, decode_context_usage,
    decode_request_metrics, decode_session_title, field, invalid, normalize_session_name,
};

impl ReplayState {
    pub(super) fn apply_setting(&mut self, record: &mut Value) -> io::Result<bool> {
        if let Some(value) = record.get("session_worktree") {
            let directory = record.get("working_directory");
            if !record
                .as_object()
                .is_some_and(|fields| fields.len() == 1 + usize::from(directory.is_some()))
            {
                return Err(invalid("invalid session worktree record"));
            }
            if let Some(change) = directory {
                if self.pending_tools.is_some() {
                    return Err(invalid(
                        "working directory changed before tool results completed",
                    ));
                }
                apply_directory_change(&mut self.config, change)?;
                self.context.instruction_range = None;
                self.review_baseline = None;
                self.context.file_checkpoints.clear();
            }
            let worktree = if value.is_null() {
                None
            } else {
                Some(SessionWorktree::decode(value)?)
            };
            if worktree
                .as_ref()
                .is_some_and(|tree| !self.config.cwd.starts_with(&tree.root))
            {
                return Err(invalid("session directory is outside the saved worktree"));
            }
            self.context.worktree = worktree;
            return Ok(true);
        }
        if let Some(change) = record.get("working_directory") {
            if !record.as_object().is_some_and(|fields| fields.len() == 1) {
                return Err(invalid("expected one working directory record"));
            }
            if self.pending_tools.is_some() {
                return Err(invalid(
                    "working directory changed before tool results completed",
                ));
            }
            apply_directory_change(&mut self.config, change)?;
            self.context.instruction_range = None;
            if self
                .context
                .worktree
                .as_ref()
                .is_some_and(|tree| !self.config.cwd.starts_with(&tree.root))
            {
                return Err(invalid("session directory is outside the saved worktree"));
            }
            self.review_baseline = None;
            self.context.file_checkpoints.clear();
            return Ok(true);
        }
        if let Some(refresh) = record.get("instruction_refresh") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one instruction refresh record"));
            }
            self.context.instruction_range =
                Some(apply_instruction_refresh(&mut self.config, refresh)?);
            self.context.system_prompt_unrecorded = false;
            return Ok(true);
        }
        if let Some(directory) = record.get("added_working_directory") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one added working directory record"));
            }
            decode_added_workspace(directory)?;
            return Ok(true);
        }
        if let Some(value) = record.get("session_name") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one session name record"));
            }
            self.name = Some(normalize_session_name(
                value
                    .as_str()
                    .ok_or_else(|| invalid("invalid session name"))?,
            )?);
            return Ok(true);
        }
        if record.get("session_title").is_some() {
            self.context.generated_title = Some(decode_session_title(record)?);
            return Ok(true);
        }
        if let Some(value) = record.get("session_color") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one session color record"));
            }
            self.context.color = match value {
                Value::Null => None,
                Value::String(color) => Some(color.clone()),
                _ => return Err(invalid("invalid session color")),
            };
            return Ok(true);
        }
        if let Some(value) = record.get("git_branch") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one Git branch record"));
            }
            self.context.git_branch = match value {
                Value::Null => None,
                Value::String(branch) => Some(branch.clone()),
                _ => return Err(invalid("invalid Git branch")),
            };
            return Ok(true);
        }
        if let Some(value) = record.get("task_list_expanded") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one task list display record"));
            }
            self.context.task_list_expanded = value
                .as_bool()
                .ok_or_else(|| invalid("invalid task list display value"))?;
            return Ok(true);
        }
        if let Some(value) = record.get("session_goal") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one session goal record"));
            }
            self.context.goal = match value {
                Value::Null => None,
                Value::String(condition)
                    if !condition.trim().is_empty() && condition.chars().count() <= 4000 =>
                {
                    Some(condition.clone())
                }
                _ => return Err(invalid("invalid session goal")),
            };
            return Ok(true);
        }
        if let Some(value) = record.get("goal_evaluation") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one goal evaluation record"));
            }
            let evaluation = GoalEvaluation::decode(value)
                .ok_or_else(|| invalid("invalid goal evaluation record"))?;
            evaluation.validate(self.context.goal.as_deref())?;
            self.context
                .record_goal_evaluation(self.messages.len(), evaluation);
            return Ok(true);
        }
        if let Some(value) = record.get("peer_idle_notice") {
            let notice = value
                .as_str()
                .filter(|_| record.as_object().is_some_and(|fields| fields.len() == 1))
                .ok_or_else(|| invalid("invalid peer idle notice record"))?;
            self.context
                .peer_idle_notices
                .push((self.messages.len(), notice.to_owned()));
            return Ok(true);
        }
        if let Some(value) = record.get("recalled_prompts") {
            if !record.as_object().is_some_and(|fields| fields.len() == 1) {
                return Err(invalid("expected one recalled prompt history record"));
            }
            let (after, entries): (usize, Vec<Value>) = serde_json::from_value(value.clone())?;
            if after > self.task_inputs.len() || entries.is_empty() {
                return Err(invalid("invalid recalled prompt history position"));
            }
            let entries = entries
                .iter()
                .map(RecalledPrompt::decode)
                .collect::<io::Result<_>>()?;
            self.context.recalled_prompts.push((after, entries));
            return Ok(true);
        }
        if let Some(value) = record.get("permission_selection") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one permission selection record"));
            }
            self.config.permissions = value
                .as_str()
                .ok_or_else(|| invalid("invalid permission selection"))?
                .into();
            self.context.select_plan_mode(&self.config.permissions);
            return Ok(true);
        }
        if let Some(value) = record.get("model_selection") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one model selection record"));
            }
            self.config.model = field(value, "model")?.into();
            self.config.effort = field(value, "effort")?.into();
            if let Some(effort) = value.get("turn_effort") {
                self.context.turn_effort = match effort {
                    Value::Null => None,
                    Value::String(effort) => Some(effort.clone()),
                    _ => return Err(invalid("invalid recorded turn effort")),
                };
            }
            return Ok(true);
        }
        if let Some(reset) = record.get("turn_selection_reset") {
            if *reset != true || record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("invalid turn selection reset"));
            }
            self.context.turn_model = None;
            self.context.turn_effort = None;
            return Ok(true);
        }
        if let Some(usage) = record.get_mut("context_usage") {
            let usage = usage.take();
            if record.as_object().is_none_or(|fields| fields.len() != 1)
                || self.pending_tools.is_some()
                || self.messages.is_empty()
            {
                return Err(invalid("invalid context usage record"));
            }
            self.context.usage = Some(decode_context_usage(&usage)?);
            return Ok(true);
        }
        if let Some(duration) = record.get("session_duration_ms") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one session duration record"));
            }
            let duration = duration
                .as_u64()
                .ok_or_else(|| invalid("invalid session duration"))?;
            self.context.session_duration_ms = self.context.session_duration_ms.max(duration);
            return Ok(true);
        }
        if let Some(usage) = record.get("request_usage") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one request usage record"));
            }
            self.context.recorded_usage.push(decode_request_metrics(
                Some(usage),
                decode_context_usage(&usage["tokens"])?,
            )?);
            return Ok(true);
        }
        if let Some(rejected) = record.get("advisor_pairing_rejected") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one Advisor pairing record"));
            }
            self.context.advisor_pairing_rejected = rejected
                .as_bool()
                .ok_or_else(|| invalid("invalid Advisor pairing record"))?;
            return Ok(true);
        }
        if let Some(tasks) = record.get_mut("scheduled_tasks").map(Value::take) {
            let Value::Array(tasks) = tasks else {
                return Err(invalid("invalid scheduled tasks record"));
            };
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one scheduled tasks record"));
            }
            self.context.scheduled_tasks = tasks;
            return Ok(true);
        }
        if let Some(value) = record.get("scheduled_run") {
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one scheduled run record"));
            }
            self.context.active_scheduled_run = if value.is_null() {
                None
            } else {
                let run = ScheduledRun::decode(value)?;
                let id = run.id.clone();
                self.context.scheduled_runs.push(run);
                Some(id)
            };
            return Ok(true);
        }
        if let Some(list) = record.get_mut("task_list").map(Value::take) {
            let Value::Object(list) = list else {
                return Err(invalid("invalid task list record"));
            };
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one task list record"));
            }
            self.context.task_list = list;
            return Ok(true);
        }
        if let Some(reads) = record.get_mut("file_reads").map(Value::take) {
            if !reads.is_array() || record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("invalid file reads record"));
            }
            self.context.file_reads = Some(Arc::new(reads));
            return Ok(true);
        }
        if let Some(manifests) = record.get_mut("mcp_skill_manifests").map(Value::take) {
            let Value::Array(manifests) = manifests else {
                return Err(invalid("invalid MCP skill manifests record"));
            };
            if record.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(invalid("expected one MCP skill manifests record"));
            }
            self.context.mcp_skill_manifests = manifests;
            return Ok(true);
        }
        Ok(false)
    }
}
