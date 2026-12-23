use noa_code_core::ToolDisposition;

use super::cron_tools::{create, delete};
use super::loop_command::loop_interval;
use super::persistence::Restore;
use super::timing::epoch_now;
use super::wakeup::{mcp_wakeup, wakeup};
use super::*;
use serde_json::json;

#[test]
fn loop_intervals_accept_prefix_and_suffix_and_round_to_cron_steps() {
    assert_eq!(
        loop_interval("15s check CI"),
        (Some("* * * * *".into()), "check CI")
    );
    assert_eq!(
        loop_interval("check CI every 2 hours"),
        (Some("0 */2 * * *".into()), "check CI")
    );
    assert_eq!(loop_interval("check CI"), (None, "check CI"));
}

#[test]
fn a_missed_recurring_schedule_runs_once_and_a_one_shot_is_removed() {
    let scheduler = Scheduler::default();
    scheduler.configure(true, true, false, Vec::new());
    let now = 1_700_000_000;
    {
        let mut state = scheduler.0.state.lock().unwrap();
        create(
            &mut state,
            &json!({"cron":"* * * * *","prompt":"Repeat."}),
            now,
        )
        .unwrap();
        create(
            &mut state,
            &json!({"cron":"* * * * *","prompt":"Once.","recurring":false}),
            now,
        )
        .unwrap();
    }
    assert!(scheduler.pop_at(now + 3600, true).is_none());
    let mut prompts = [
        scheduler.pop_at(now + 3600, false).unwrap().prompt,
        scheduler.pop_at(now + 3600, false).unwrap().prompt,
    ];
    prompts.sort();
    assert_eq!(prompts, ["Once.", "Repeat."]);
    assert!(scheduler.pop_at(now + 3600, false).is_none());
    assert_eq!(
        scheduler.pop_at(now + 3700, false).unwrap().prompt,
        "Repeat."
    );
}

#[test]
fn a_dynamic_loop_keeps_its_input_and_stops_when_requested() {
    let scheduler = Scheduler::default();
    scheduler.configure(true, true, true, Vec::new());
    let (mut turn, _) = scheduler
        .prepare_turn("/loop Check CI.", None, true)
        .unwrap();
    let now = epoch_now();
    {
        let mut state = scheduler.0.state.lock().unwrap();
        let request =
            json!({"delaySeconds":1,"prompt":"Check CI.","noop":false,"reason":"CI is running"});
        let scheduled = wakeup(&mut state, &request, now).unwrap();
        assert_eq!(
            scheduled.disposition,
            ToolDisposition::Completed(Some(
                json!({"scheduledFor":(now + 60) * 1000,"clampedDelaySeconds":60,"wasClamped":true})
            ))
        );
    }
    turn.as_mut().unwrap().complete();
    drop(turn);
    assert!(scheduler.pop_at(now + 59, true).is_none());
    let fired = scheduler.pop_at(now + 60, true).unwrap();
    assert_eq!(fired.prompt, "Check CI.");
    let (turn, _) = scheduler
        .prepare_turn(&fired.prompt, Some(&fired), true)
        .unwrap();
    let stopped = wakeup(
        &mut scheduler.0.state.lock().unwrap(),
        &json!({"stop":true}),
        now,
    )
    .unwrap();
    assert!(
        matches!(stopped.disposition, ToolDisposition::Completed(Some(response)) if response["cancelledWakeups"] == 0)
    );
    drop(turn);
    assert!(!scheduler.has_jobs());
}

#[test]
fn stopping_a_loop_reports_only_the_cancelled_wakeup() {
    let scheduler = Scheduler::default();
    scheduler.configure(true, true, false, Vec::new());
    let (_turn, _) = scheduler
        .prepare_turn("/loop Check CI.", None, true)
        .unwrap();
    let now = epoch_now();
    let mut state = scheduler.0.state.lock().unwrap();
    create(
        &mut state,
        &json!({"cron":"* * * * *","prompt":"Other job"}),
        now,
    )
    .unwrap();
    wakeup(
        &mut state,
        &json!({"delaySeconds":90,"prompt":"Check CI.","noop":true,"reason":"Pending"}),
        now,
    )
    .unwrap();
    let stopped = wakeup(&mut state, &json!({"stop":true}), now).unwrap();
    assert_eq!(
        stopped.disposition,
        ToolDisposition::Completed(Some(
            json!({"scheduledFor":0,"clampedDelaySeconds":0,"wasClamped":false,"stopped":true,"cancelledWakeups":1})
        ))
    );
    assert_eq!(state.jobs.len(), 1);
}

#[test]
fn mcp_wakeups_round_to_a_minute_within_the_delay_window() {
    let minute = 1_800_000_000_000;
    let mut state = State::default();
    for (second, input, delay, clamped, minutes) in [
        (44, 59.49, 60, true, 2),
        (44, 59.5, 60, false, 2),
        (44, 61.5, 62, false, 2),
        (44, 180.1, 180, false, 4),
        (14, 270.0, 270, false, 4),
        (16, 270.0, 270, false, 5),
        (44, 275.5, 276, false, 5),
        (44, 300.49, 300, false, 5),
        (44, 300.5, 301, false, 6),
        (14, 3600.0, 3600, false, 59),
        (16, 3600.0, 3600, false, 60),
        (44, 3600.5, 3600, true, 60),
    ] {
        let now = minute + second * 1000;
        let args = json!({"delaySeconds":input,"reason":"","prompt":"Fixture"});
        let reply = mcp_wakeup(&mut state, &args, now).unwrap();
        let expected = minute + minutes * 60_000;
        assert_eq!(
            reply.disposition,
            ToolDisposition::Completed(Some(json!({
                "scheduledFor":expected,"clampedDelaySeconds":delay,"wasClamped":clamped,
            }))),
            "{input}"
        );
        let wakeup = state.mcp_wakeup.as_ref().unwrap();
        assert_eq!(wakeup.scheduled_for, expected);
        assert!(wakeup.next_fire_at <= expected as f64);
        assert!(wakeup.next_fire_at >= (now + delay * 1000).min(expected) as f64);
    }
}

#[test]
fn mcp_wakeup_can_replace_the_pending_check_at_the_cron_limit() {
    let now = 1_800_000_000;
    let mut state = State {
        enabled: true,
        ..State::default()
    };
    let args = json!({"cron":"0 4 * * *","prompt":"Fixture"});
    for _ in 0..MAX_TASKS {
        create(&mut state, &args, now).unwrap();
    }
    let wake = json!({"delaySeconds":60,"reason":"Fixture","prompt":"Wake"});
    mcp_wakeup(&mut state, &wake, now * 1000).unwrap();
    let previous = state.mcp_wakeup.as_ref().unwrap().id.clone();
    mcp_wakeup(&mut state, &wake, now * 1000).unwrap();
    assert_ne!(state.mcp_wakeup.as_ref().unwrap().id, previous);
    let id = state.jobs.keys().next().unwrap().clone();
    delete(&mut state, &json!({"id":id})).unwrap();
    assert!(create(&mut state, &args, now).is_err());
    mcp_wakeup(&mut state, &json!({"stop":true}), now * 1000).unwrap();
    assert!(create(&mut state, &args, now).is_ok());
}

#[test]
fn resume_keeps_eligible_cron_jobs_without_replaying_a_missed_fire() {
    let scheduler = Scheduler::default();
    scheduler.configure(true, true, false, Vec::new());
    let now = 1_700_000_000;
    let task = |id, prompt, next, expires| {
        json!({
            "id":id,"cron":"* * * * *","prompt":prompt,"next":next,"expires":expires,
        })
    };
    scheduler.restore_at(
        &[
            task("00000001", "Repeating", now - 61, Some(now + EXPIRY)),
            task("00000002", "Expired", now - 61, Some(now - 3)),
            task("00000003", "Missed", now - 61, None),
            task("00000004", "Future", now + 3600, None),
        ],
        now,
        Restore::Resume,
    );
    assert!(scheduler.pop_at(now, false).is_none());
    let restored = scheduler.snapshot(false);
    assert_eq!(restored.len(), 2);
    assert_eq!(restored[0]["prompt"], "Repeating");
    assert!(restored[0]["next"].as_i64().unwrap() > now);
    assert_eq!(restored[1]["next"], now + 3600);
}

#[test]
fn live_handoff_runs_due_schedules_once_and_preserves_the_loop_iteration() {
    let source = Scheduler::default();
    source.configure(true, true, false, Vec::new());
    let now = epoch_now();
    let (mut first, _) = source.prepare_turn("/loop Check CI.", None, true).unwrap();
    let mut state = source.0.state.lock().unwrap();
    let loop_id = state.turn.as_ref().unwrap().id.clone();
    wakeup(
        &mut state,
        &json!({"delaySeconds":60,"prompt":"Check CI.","noop":true,"reason":"Pending"}),
        now - 61,
    )
    .unwrap();
    create(
        &mut state,
        &json!({"cron":"* * * * *","prompt":"Reminder","recurring":false}),
        now - 120,
    )
    .unwrap();
    drop(state);
    first.as_mut().unwrap().complete();
    drop(first);

    let saved = source.snapshot(true);
    assert_eq!(source.snapshot(false).len(), 1);
    let receiver = Scheduler::default();
    receiver.configure(true, true, false, Vec::new());
    assert!(!receiver.restore_at(
        &saved,
        now,
        Restore::Background {
            handoff: true,
            paused_turn: false
        },
    ));
    assert_eq!(receiver.snapshot(true), saved);
    let due = receiver.pop_at(now, true).unwrap();
    assert_eq!(due.prompt, "Check CI.");
    let dynamic = due.dynamic.unwrap();
    assert_eq!(dynamic.id, loop_id);
    assert_eq!(dynamic.iteration, 2);
    assert_eq!(receiver.pop_at(now, false).unwrap().prompt, "Reminder");
    assert!(receiver.pop_at(now, false).is_none());

    receiver.restore_at(&saved, now, Restore::Resume);
    assert!(!receiver.has_jobs());
    assert!(receiver.restore_at(
        &saved,
        now,
        Restore::Background {
            handoff: false,
            paused_turn: false
        },
    ));
    assert!(!receiver.has_jobs());
    assert!(!receiver.restore_at(
        &saved,
        now - 2,
        Restore::Background {
            handoff: false,
            paused_turn: false
        },
    ));
    assert_eq!(receiver.deadline(true), Some(now - 1));
}

#[test]
fn a_pending_loop_turn_can_schedule_again_after_a_model_checkpoint() {
    let source = Scheduler::default();
    source.configure(true, true, false, Vec::new());
    let (mut turn, _) = source.prepare_turn("/loop Check CI.", None, true).unwrap();
    turn.as_mut().unwrap().pause();
    drop(turn);
    let now = epoch_now();
    let saved = source.snapshot(true);
    assert!(source.snapshot(false).is_empty());
    let receiver = Scheduler::default();
    receiver.configure(true, true, false, Vec::new());
    receiver.restore_at(
        &saved,
        now,
        Restore::Background {
            handoff: true,
            paused_turn: false,
        },
    );
    assert!(receiver.resume_turn().is_none());
    receiver.restore_at(
        &saved,
        now,
        Restore::Background {
            handoff: true,
            paused_turn: true,
        },
    );
    let mut turn = receiver.resume_turn().unwrap();
    wakeup(
        &mut receiver.0.state.lock().unwrap(),
        &json!({"delaySeconds":60,"prompt":"Check CI.","noop":true,"reason":"Pending"}),
        now,
    )
    .unwrap();
    turn.complete();
    drop(turn);
    assert!(receiver.resume_turn().is_none());
    let due = receiver.pop_at(now + 60, true).unwrap();
    assert_eq!(due.dynamic.unwrap().id, saved[0]["loop_turn"]["id"]);
}
