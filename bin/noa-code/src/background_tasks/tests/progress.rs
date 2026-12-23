use super::super::progress::{SubagentProgress, subagent_task_progress_event};
use super::*;

#[test]
fn worker_checkin_schedule_parses_strictly_and_repeats_last_wait() {
    assert!(WorkerCheckinSchedule::parse("").is_none());
    assert!(WorkerCheckinSchedule::parse("0").is_none());
    assert!(WorkerCheckinSchedule::parse("86401").is_none());
    assert!(WorkerCheckinSchedule::parse("600s").is_none());
    assert!(WorkerCheckinSchedule::parse(" 600").is_none());
    assert!(WorkerCheckinSchedule::parse("+600").is_none());
    assert!(WorkerCheckinSchedule::parse("600,").is_none());

    let mut schedule = WorkerCheckinSchedule::parse("600,1800,3600").unwrap();
    assert_eq!(schedule.next_wait(), std::time::Duration::from_secs(600));
    assert_eq!(schedule.next_wait(), std::time::Duration::from_secs(1800));
    assert_eq!(schedule.next_wait(), std::time::Duration::from_secs(3600));
    assert_eq!(schedule.next_wait(), std::time::Duration::from_secs(3600));
    schedule.reset();
    assert_eq!(schedule.next_wait(), std::time::Duration::from_secs(600));
}

#[test]
fn agent_progress_summary_policy_honors_disable_env() {
    assert_eq!(AgentProgressSummaryPolicy::QUERY_SOURCE, "agent_summary");
    let enabled = AgentProgressSummaryPolicy {
        sdk_enabled: true,
        disabled_by_env: false,
    };
    assert!(enabled.should_request_summary());
    let with_summary = subagent_task_progress_event(
        SubagentProgress {
            task_id: "task-1",
            tool_use_id: Some("call-1"),
            description: "Audit auth",
            subagent_type: Some("Explore"),
            usage: (120, 3, 450),
            last_tool_name: Some("Grep"),
            summary: Some("Running auth module tests"),
        },
        enabled,
    );
    assert_eq!(with_summary["subtype"], "task_progress");
    assert_eq!(with_summary["summary"], "Running auth module tests");

    let disabled = AgentProgressSummaryPolicy {
        sdk_enabled: true,
        disabled_by_env: true,
    };
    assert!(!disabled.should_request_summary());
    let without_summary = subagent_task_progress_event(
        SubagentProgress {
            task_id: "task-1",
            tool_use_id: Some("call-1"),
            description: "Audit auth",
            subagent_type: Some("Explore"),
            usage: (120, 3, 450),
            last_tool_name: Some("Grep"),
            summary: Some("Running auth module tests"),
        },
        disabled,
    );
    assert_eq!(without_summary["subtype"], "task_progress");
    assert!(without_summary.get("summary").is_none());
}
