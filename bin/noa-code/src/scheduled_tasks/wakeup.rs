use super::cron;
use noa_code_core::ToolOutput;
use serde_json::{Value, json};

use super::state::{McpWakeup, State, new_id};
use super::{DYNAMIC, MAX_TASKS};

pub(super) fn mcp_wakeup(
    state: &mut State,
    input: &Value,
    now_ms: i64,
) -> Result<ToolOutput, String> {
    if input["stop"] == true {
        let cancelled = usize::from(state.mcp_wakeup.take().is_some());
        return Ok(stopped_wakeup("Loop stopped.", cancelled));
    }
    let delay = input["delaySeconds"]
        .as_f64()
        .filter(|_| input["reason"].is_string())
        .ok_or("`delaySeconds` and `reason` are required when `stop` is not true.")?;
    let prompt = input["prompt"]
        .as_str()
        .ok_or("`prompt` is required when `stop` is not true.")?;
    let requested = delay.round();
    let delay = requested.clamp(60.0, 3600.0) as i64;
    let target = now_ms + delay * 1000;
    let max_delay = if delay <= 300 { 285 } else { 3585 };
    let latest = (now_ms + max_delay * 1000).div_euclid(60_000) * 60_000;
    let scheduled_for = ((target + 59_999).div_euclid(60_000) * 60_000).min(latest);
    if let Some(project) = &mut state.project {
        project.refresh(true);
    }
    let id = new_id(state).map_err(|error| error.to_string())?;
    let mut next_fire_at = scheduled_for as f64;
    if matches!(cron::minute(scheduled_for / 1000), Some(0 | 30)) {
        let seed = u32::from_str_radix(&id, 16).expect("eight hexadecimal job ID digits");
        let jitter = f64::from(seed) * 90_000.0 / 4_294_967_296.0;
        next_fire_at = (next_fire_at - jitter).max(target.min(scheduled_for) as f64);
    }
    state.mcp_wakeup = Some(McpWakeup {
        id,
        scheduled_for,
        next_fire_at,
        prompt: prompt.to_owned(),
    });
    Ok(ToolOutput::ok("").with_response(json!({
        "scheduledFor":scheduled_for,"clampedDelaySeconds":delay,"wasClamped":delay as f64 != requested,
    })))
}

pub(super) fn wakeup(state: &mut State, input: &Value, now: i64) -> Result<ToolOutput, String> {
    let dynamic = state
        .turn
        .clone()
        .ok_or("There is no active self-paced loop.")?;
    if input["stop"] == true {
        return Ok(stop_wakeup(state, &dynamic.id, "Loop stopped."));
    }
    let delay = input["delaySeconds"]
        .as_f64()
        .ok_or("ScheduleWakeup requires delaySeconds.")?;
    let reason = input["reason"]
        .as_str()
        .filter(|reason| !reason.trim().is_empty())
        .ok_or("ScheduleWakeup requires a reason.")?;
    let original = if dynamic.original.is_empty() {
        DYNAMIC
    } else {
        &dynamic.original
    };
    if input["prompt"].as_str() != Some(original) || !input["noop"].is_boolean() {
        return Err(
            "ScheduleWakeup requires the original loop input and a boolean noop flag.".into(),
        );
    }
    let clamped_delay = delay.ceil().clamp(60.0, 3600.0) as i64;
    let next = now + clamped_delay;
    if next > dynamic.expires {
        return Ok(stop_wakeup(
            state,
            &dynamic.id,
            "Loop reached its 30-day expiry.",
        ));
    }
    if state.jobs.len() >= MAX_TASKS && !state.jobs.contains_key(&dynamic.id) {
        return Err("The session already has 50 scheduled tasks.".into());
    }
    state.add_wakeup(dynamic, next);
    let report = format!("Next loop iteration at {}. {reason}", cron::display(next));
    Ok(ToolOutput::ok(report).with_response(json!({
        "scheduledFor":next * 1000,
        "clampedDelaySeconds":clamped_delay,
        "wasClamped":!(60.0..=3600.0).contains(&delay),
    })))
}

fn stop_wakeup(state: &mut State, id: &str, report: &str) -> ToolOutput {
    let cancelled = usize::from(state.jobs.remove(id).is_some());
    state.turn = None;
    stopped_wakeup(report, cancelled)
}

fn stopped_wakeup(report: &str, cancelled: usize) -> ToolOutput {
    ToolOutput::ok(report).with_response(json!({
        "scheduledFor":0,"clampedDelaySeconds":0,"wasClamped":false,
        "stopped":true,"cancelledWakeups":cancelled,
    }))
}
