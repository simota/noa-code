use std::io;
use std::sync::Arc;

use noa_code_core::{FileLineChanges, Message, PlanUpdate, Role, TokenUsage};
use serde_json::{Map, Value, json};

use super::{
    FileCheckpointRef, GoalEvaluation, GoalVerdict, PromptCacheHistory, ReplyMetadata,
    ScheduledRun, SessionWorktree, invalid,
};
use crate::{ClassifierContexts, ContextCompaction, RecordedUsage, StartHookOutputs};

#[derive(Default)]
pub struct SessionContext {
    pub session_duration_ms: u64,
    pub line_changes: FileLineChanges,
    pub turn_line_changes: FileLineChanges,
    pub compaction: Option<ContextCompaction>,
    pub advisor_pairing_rejected: bool,
    pub classifier_contexts: ClassifierContexts,
    pub instruction_range: Option<std::ops::Range<usize>>,
    pub system_prompt_unrecorded: bool,
    pub code_mode: bool,
    pub usage: Option<TokenUsage>,
    pub plan_draft: Option<String>,
    pub approved_plan: Option<Arc<str>>,
    pub file_checkpoints: Vec<FileCheckpointRef>,
    pub file_reads: Option<Arc<Value>>,
    pub mcp_skill_manifests: Vec<Value>,
    pub recalled_prompts: Vec<(usize, Vec<RecalledPrompt>)>,
    pub color: Option<String>,
    pub generated_title: Option<String>,
    pub goal: Option<String>,
    pub goal_evaluations: Vec<(usize, GoalEvaluation)>,
    pub peer_idle_notices: Vec<(usize, String)>,
    pub recorded_usage: Vec<RecordedUsage>,
    pub replies: Vec<ReplyMetadata>,
    pub prompt_cache: PromptCacheHistory,
    pub scheduled_tasks: Vec<Value>,
    pub scheduled_runs: Vec<ScheduledRun>,
    pub active_scheduled_run: Option<Arc<str>>,
    pub start_hook_outputs: Arc<StartHookOutputs>,
    pub remaining_model_requests: Option<usize>,
    pub paused_after_tools: bool,
    pub turn_effort: Option<String>,
    pub task_list: Map<String, Value>,
    pub turn_model: Option<String>,
    pub task_list_expanded: bool,
    pub worktree: Option<SessionWorktree>,
    pub git_branch: Option<String>,
}

impl SessionContext {
    pub(super) fn record_goal_evaluation(&mut self, after: usize, evaluation: GoalEvaluation) {
        if evaluation.verdict != GoalVerdict::Continue {
            self.goal = None;
        }
        self.goal_evaluations.push((after, evaluation));
    }

    pub(super) fn truncate_message_metadata(&mut self, messages: &[Message]) {
        let prompts = messages
            .iter()
            .filter(|message| message.has_user_input())
            .count();
        self.recalled_prompts.retain(|(after, _)| *after <= prompts);
        self.goal_evaluations
            .retain(|(after, _)| *after <= messages.len());
        self.peer_idle_notices
            .retain(|(after, _)| *after <= messages.len());
        self.classifier_contexts
            .retain(|&(index, _), _| index < messages.len());
        self.replies.truncate(
            messages
                .iter()
                .filter(|message| message.role == Role::Assistant)
                .count(),
        );
    }

    pub(super) fn apply_plan_update(&mut self, update: &PlanUpdate) -> Option<String> {
        match update {
            PlanUpdate::Draft(draft) => {
                self.plan_draft = Some(draft.clone());
                self.approved_plan = None;
                Some("plan".into())
            }
            PlanUpdate::Mode(mode) => {
                self.plan_draft = None;
                self.select_plan_mode(mode);
                Some(mode.clone())
            }
            PlanUpdate::Approved(plan) => {
                self.approve_plan(&plan.text);
                Some(plan.permission_mode.clone())
            }
            PlanUpdate::Reset(_) => None,
        }
    }

    pub(super) fn approve_plan(&mut self, text: &str) {
        self.plan_draft = None;
        self.approved_plan = Some(text.into());
    }

    pub(super) fn select_plan_mode(&mut self, mode: &str) {
        if mode == "plan" {
            self.approved_plan = None;
        } else {
            self.plan_draft = None;
        }
    }
}

pub(super) struct PromptContext {
    turn_line_changes: FileLineChanges,
    compaction: Option<ContextCompaction>,
    usage: Option<TokenUsage>,
    task_list: Map<String, Value>,
    file_reads: Option<Arc<Value>>,
    start_hook_outputs: Arc<StartHookOutputs>,
    cache_rebuild_pending: bool,
    approved_plan: Option<Arc<str>>,
}

impl PromptContext {
    pub(super) fn capture(context: &SessionContext) -> Self {
        Self {
            turn_line_changes: context.turn_line_changes,
            compaction: context.compaction.clone(),
            usage: context.usage.clone(),
            task_list: context.task_list.clone(),
            file_reads: context.file_reads.clone(),
            start_hook_outputs: context.start_hook_outputs.clone(),
            cache_rebuild_pending: context.prompt_cache.awaiting_rebuild,
            approved_plan: context.approved_plan.clone(),
        }
    }

    pub(super) fn restore(&self, context: &mut SessionContext) {
        context.turn_line_changes = self.turn_line_changes;
        context.compaction = self.compaction.clone();
        context.usage.clone_from(&self.usage);
        context.prompt_cache.awaiting_rebuild = self.cache_rebuild_pending;
        context.plan_draft = None;
        context.approved_plan.clone_from(&self.approved_plan);
        context.task_list.clone_from(&self.task_list);
        context.file_reads.clone_from(&self.file_reads);
        context
            .start_hook_outputs
            .clone_from(&self.start_hook_outputs);
    }
}

pub(super) fn rewind_prompt_index(messages: &[Message], before: usize) -> io::Result<usize> {
    if !messages.get(before).is_some_and(Message::has_user_input) {
        return Err(invalid("rewind must select a user prompt"));
    }
    Ok(messages[..before]
        .iter()
        .filter(|message| message.has_user_input())
        .count())
}

pub(super) fn validate_partial_compaction(
    messages: &[Message],
    previous: Option<&ContextCompaction>,
    range: &std::ops::Range<usize>,
) -> io::Result<()> {
    let prompt = if range.start == 0 {
        if range.end == messages.len() {
            0
        } else {
            range.end
        }
    } else if range.end == messages.len() {
        range.start
    } else {
        return Err(invalid("invalid partial compaction range"));
    };
    if range.is_empty()
        || !messages.get(prompt).is_some_and(Message::has_user_input)
        || previous.is_some_and(|compaction| compaction.contains(prompt))
    {
        return Err(invalid(
            "partial compaction must select a visible user prompt",
        ));
    }
    if previous.is_some_and(|compaction| !compaction.has_new_messages(range)) {
        return Err(invalid("no new messages to summarize"));
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecalledClipboard {
    pub run: Option<String>,
    pub offset: u64,
    pub length: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecalledPrompt {
    pub text: String,
    pub clipboard: Option<RecalledClipboard>,
}

impl From<String> for RecalledPrompt {
    fn from(text: String) -> Self {
        Self {
            text,
            clipboard: None,
        }
    }
}

impl RecalledPrompt {
    pub(super) fn encode(&self) -> Value {
        if let Some(clipboard) = &self.clipboard {
            json!({
                "text":self.text,
                "clipboard":{
                    "run":clipboard.run,
                    "offset":clipboard.offset,
                    "length":clipboard.length,
                },
            })
        } else {
            json!(self.text)
        }
    }

    pub(super) fn decode(value: &Value) -> io::Result<Self> {
        if let Some(text) = value.as_str() {
            return Ok(text.to_owned().into());
        }
        let invalid = || invalid("invalid recalled clipboard prompt");
        let text = value["text"].as_str().ok_or_else(invalid)?.to_owned();
        let source = &value["clipboard"];
        let run = match source.get("run") {
            Some(Value::Null) => None,
            Some(Value::String(run)) if run.len() == 36 => Some(run.clone()),
            _ => return Err(invalid()),
        };
        let offset = source["offset"].as_u64().ok_or_else(invalid)?;
        let length = source["length"]
            .as_u64()
            .and_then(|length| usize::try_from(length).ok())
            .filter(|length| *length > 0)
            .ok_or_else(invalid)?;
        Ok(Self {
            text,
            clipboard: Some(RecalledClipboard {
                run,
                offset,
                length,
            }),
        })
    }
}
