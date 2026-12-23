use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_core::{FileLineChanges, Message, PlanUpdate, StopReason, TokenUsage};
use serde_json::{Map, Value};

use super::Rewind;
use crate::{
    AutoCompactionBoundary, ContextCompaction, RecordedUsage, StartHookOutputs,
    compaction::ContextSummary,
    session::{
        GoalEvaluation, ReviewBaseline, ScheduledRun, SessionWorktree, TaskInput, completed_record,
        context_exceeded_record, interrupted_record, message_record,
    },
};

pub(super) enum Record {
    Message {
        stop: Option<StopReason>,
        baseline: Option<ReviewBaseline>,
        turn_model: Option<String>,
        turn_context: bool,
        start_hook_outputs: Option<Arc<StartHookOutputs>>,
    },
    ModelReply(StopReason, RecordedUsage, Option<AutoCompactionBoundary>),
    RequestUsage(RecordedUsage),
    AdvisorPairingRejected,
    Checkpoint(Checkpoint),
    ToolBatch,
    ToolDispatch(Vec<usize>),
    ToolDeferred,
    ToolResult(usize, Option<PlanUpdate>, Option<String>, FileLineChanges),
    ToolResultsComplete,
    ConversationEnded,
    PlanApproved(ContextCompaction, String),
    PermissionSelection(String),
    Rename(String),
    Title(String),
    Color(Option<String>),
    GitBranch(Option<String>),
    Goal(Option<String>),
    GoalEvaluation(GoalEvaluation),
    TaskListExpanded(bool),
    DirectoryChanged(PathBuf, String),
    InstructionRefresh(String, std::ops::Range<usize>),
    Worktree(Option<SessionWorktree>, Option<(PathBuf, String)>),
    Rewound(Rewind),
}

pub(super) enum Checkpoint {
    Completed(String),
    TurnPaused { remaining: usize, after_tools: bool },
    Rejected { reason: String, report: String },
    Interrupted,
    ContextExceeded,
    BudgetExceeded,
    Compacted(ContextSummary),
    ContextUsage(TokenUsage),
    PlanDraft(String),
    ScheduledTasks(Vec<serde_json::Value>),
    ScheduledRun(Option<ScheduledRun>),
    TaskList(Map<String, Value>),
    PeerIdleNotice(String),
    FileReads(Arc<Value>),
    McpSkillManifests(Vec<Value>),
    TurnSelectionReset,
}

impl Checkpoint {
    pub(super) fn encode(&self) -> serde_json::Value {
        match self {
            Self::Completed(report) => completed_record(report),
            Self::TurnPaused {
                remaining,
                after_tools,
            } => serde_json::json!({
                "turn_paused": true, "remaining_model_requests": remaining,
                "after_tools": after_tools
            }),
            Self::Rejected { reason, report } => {
                serde_json::json!({"rejected_completion": {"reason": reason, "report": report}})
            }
            Self::Interrupted => interrupted_record(),
            Self::ContextExceeded => context_exceeded_record(),
            Self::BudgetExceeded => serde_json::json!({"budget_exceeded":true}),
            Self::Compacted(compaction) => compaction.encode(),
            Self::PlanDraft(draft) => serde_json::json!({"plan_draft": draft}),
            Self::ContextUsage(usage) => serde_json::json!({"context_usage": encode_usage(usage)}),
            Self::ScheduledTasks(tasks) => serde_json::json!({"scheduled_tasks":tasks}),
            Self::ScheduledRun(run) => {
                serde_json::json!({"scheduled_run":run.as_ref().map(ScheduledRun::encode)})
            }
            Self::TaskList(list) => serde_json::json!({"task_list":list}),
            Self::PeerIdleNotice(notice) => serde_json::json!({"peer_idle_notice":notice}),
            Self::FileReads(reads) => serde_json::json!({"file_reads":reads.as_ref()}),
            Self::McpSkillManifests(manifests) => {
                serde_json::json!({"mcp_skill_manifests":manifests})
            }
            Self::TurnSelectionReset => serde_json::json!({"turn_selection_reset":true}),
        }
    }
}

pub(super) fn tool_batch_record(message: &Message) -> Value {
    let mut record = message_record(message, Some(&StopReason::ToolUse), None);
    record["tracked_tool_batch"] = Value::Bool(true);
    record
}

pub(super) fn model_reply_record(
    message: &Message,
    stop: &StopReason,
    usage: &RecordedUsage,
    boundary: Option<AutoCompactionBoundary>,
) -> Value {
    let mut record = if *stop == StopReason::ToolUse {
        tool_batch_record(message)
    } else {
        message_record(message, Some(stop), None)
    };
    record["model_usage"] = if usage.tokens == TokenUsage::default() {
        Value::Null
    } else {
        encode_usage(&usage.tokens)
    };
    if usage.model.is_some() || usage.api_duration_ms.is_some() || usage.activity.is_some() {
        record["request_metrics"] = request_metrics(usage);
    }
    if let Some(boundary) = boundary {
        record["compact_boundary"] = serde_json::json!({
            "trigger": "auto",
            "pre_tokens": boundary.pre_tokens,
        });
    }
    record
}

fn request_metrics(usage: &RecordedUsage) -> Value {
    let mut metrics =
        serde_json::json!({"model": usage.model, "duration_ms": usage.api_duration_ms});
    if let Some(effort) = &usage.effort {
        metrics["effort"] = Value::from(effort.as_str());
    }
    if let Some(activity) = &usage.activity {
        metrics["activity"] =
            serde_json::json!({"id": activity.id, "unix_seconds": activity.unix_seconds});
        if let Some(servers) = &activity.mcp_servers {
            metrics["activity"]["mcp_servers"] = serde_json::json!(servers);
        }
        if let Some(inputs) = &activity.cache_inputs {
            metrics["activity"]["cache_inputs"] = serde_json::json!({
                "scope": inputs.scope, "tools": inputs.tools, "system": inputs.system,
            });
        }
        if let Some(extensions) = &activity.extensions {
            metrics["activity"]["extensions"] = serde_json::json!({
                "skills": extensions.skills, "subagent": extensions.subagent, "plugins": extensions.plugins,
            });
            if let Some(run) = &extensions.scheduled_run {
                metrics["activity"]["extensions"]["scheduled_run"] = run.as_str().into();
            }
        }
    }
    metrics
}

pub(super) fn request_usage_record(usage: &RecordedUsage) -> Value {
    let mut request = request_metrics(usage);
    request["tokens"] = encode_usage(&usage.tokens);
    serde_json::json!({"request_usage": request})
}

fn encode_usage(usage: &TokenUsage) -> Value {
    let mut value = serde_json::json!({
        "input_tokens": usage.input_tokens,
        "output_tokens": usage.output_tokens,
        "cache_read_input_tokens": usage.cache_read_input_tokens,
        "cache_write_input_tokens": usage.cache_write_input_tokens,
    });
    if usage.fast {
        value["speed"] = Value::from("fast");
    }
    if let Some(requests) = usage.web_search_requests {
        value["web_search_requests"] = Value::from(requests);
    }
    if let Some(pricing) = usage.web_search_pricing {
        value["web_search_pricing"] = Value::from(pricing.as_str());
    }
    if let Some(one_hour) = usage.one_hour_cache_write_input_tokens {
        value["one_hour_cache_write_input_tokens"] = Value::from(one_hour);
    }
    if let Some(geo) = usage.inference_geo {
        value["inference_geo"] = Value::from(geo.as_str());
    }
    if !usage.advisor_usage.is_empty() {
        value["advisor_usage"] = usage.encode_advisor_usage();
    }
    value
}

pub(super) fn plan_approval_record(context: &ContextCompaction, permission_mode: &str) -> Value {
    serde_json::json!({"plan_approval": {
        "after": context.after(),
        "plan": context.summary(),
        "permission_mode": permission_mode
    }})
}

pub(in crate::session) fn name_record(name: &str) -> Value {
    serde_json::json!({"session_name": name})
}

pub(super) fn title_record(title: &str) -> Value {
    serde_json::json!({"session_title": title})
}

pub(in crate::session) fn advisor_pairing_record(rejected: bool) -> Value {
    serde_json::json!({"advisor_pairing_rejected": rejected})
}

pub(super) fn instruction_refresh_record(system: &str, range: &std::ops::Range<usize>) -> Value {
    serde_json::json!({"instruction_refresh":{"system":system,"range":range}})
}

pub(in crate::session) fn directory_record(cwd: &Path, system: &str) -> Value {
    serde_json::json!({"working_directory": {"cwd": cwd, "system": system}})
}

pub(in crate::session) fn worktree_record(
    worktree: Option<&SessionWorktree>,
    directory: Option<(&Path, &str)>,
) -> Value {
    let mut record = directory.map_or_else(
        || serde_json::json!({}),
        |(cwd, system)| directory_record(cwd, system),
    );
    record["session_worktree"] = worktree.map_or(Value::Null, SessionWorktree::encode);
    record
}

pub(super) fn permission_record(mode: &str) -> Value {
    serde_json::json!({"permission_selection": mode})
}

pub(super) fn input_record(
    message: &Message,
    stop: Option<&StopReason>,
    baseline: Option<&ReviewBaseline>,
    task: Option<&TaskInput>,
    turn_model: Option<&str>,
    turn_context: bool,
    start_hook_outputs: Option<&StartHookOutputs>,
) -> Value {
    let mut record = message_record(message, stop, baseline);
    if turn_context {
        record["turn_context"] = Value::Bool(true);
    }
    if let Some(outputs) = start_hook_outputs {
        record["start_hook_outputs"] = serde_json::json!(outputs);
    }
    if let Some(task) = task {
        record["task_input"] = task.encode();
        if let Some(model) = turn_model {
            record["turn_model"] = Value::String(model.to_owned());
        }
    }
    record
}

pub(super) fn with_line_changes(mut record: Value, changes: FileLineChanges) -> Value {
    if changes != FileLineChanges::default() {
        record["tool_result"]["line_changes"] =
            serde_json::json!({"added":changes.added,"removed":changes.removed});
    }
    record
}

pub(super) fn conversation_ended_record() -> Value {
    serde_json::json!({"conversation_ended":true})
}
