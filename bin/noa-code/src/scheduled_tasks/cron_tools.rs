use super::Cron;
use super::cron;
use noa_code_core::ToolOutput;
use serde_json::{Value, json};

use super::state::{Job, Schedule, State, new_id};
use super::timing::next_cron;
use super::{EXPIRY, MAX_TASKS};

pub(super) fn create(state: &mut State, input: &Value, now: i64) -> Result<ToolOutput, String> {
    if !state.enabled {
        return Err("Scheduled tasks are disabled.".into());
    }
    let cron = Cron::parse(input["cron"].as_str().unwrap_or_default())?;
    let prompt = input["prompt"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or("CronCreate requires a prompt.")?;
    let option = |field, default| {
        input.get(field).map_or(Ok(default), |value| {
            value.as_bool().ok_or("Schedule flags must be booleans.")
        })
    };
    let recurring = option("recurring", true)?;
    let keep_on_disk = option("durable", false)?;
    let project_count = state.project.as_mut().map_or(0, |project| {
        project.refresh(true);
        project.jobs.len()
    });
    let session_count = state.jobs.len() + usize::from(state.mcp_wakeup.is_some());
    if session_count + project_count >= MAX_TASKS {
        return Err("The session already has 50 scheduled tasks.".into());
    }
    let id = new_id(state).map_err(|error| error.to_string())?;
    let next =
        next_cron(&cron, &id, now, recurring).ok_or("The cron expression has no matching date.")?;
    let expires = recurring.then_some(now + EXPIRY);
    let stored = if let Some(project) = state
        .project
        .as_mut()
        .filter(|project| keep_on_disk && project.writable())
    {
        let mut entry = json!({
            "id":id, "cron":cron.expression, "prompt":prompt, "createdAt":now * 1000,
            "recurring":recurring, "nextFireAt":next * 1000,
        });
        if recurring {
            entry["maxAgeMs"] = json!(EXPIRY * 1000);
        }
        project
            .insert(entry, session_count)
            .map_err(|error| format!("Cannot save project scheduled task: {error}"))?;
        true
    } else {
        false
    };
    let report = format!(
        "Scheduled {id} on {schedule}, next run {next}.{storage}",
        schedule = cron.expression,
        next = cron::display(next),
        storage = if stored {
            " Saved to .claude/scheduled_tasks.json."
        } else if keep_on_disk {
            " Session-only."
        } else {
            ""
        }
    );
    let mut response = json!({
        "id":id, "humanSchedule":human_schedule(&cron.expression),
        "recurring":recurring,"durable":stored,"nextFireAt":next * 1000,
    });
    if recurring {
        response["maxAgeMs"] = json!(EXPIRY * 1000);
    }
    if !stored {
        state.jobs.insert(
            id,
            Job {
                next,
                prompt: prompt.to_owned(),
                schedule: Schedule::Cron { cron, expires },
            },
        );
    }
    Ok(ToolOutput::ok(report).with_response(response))
}

fn human_schedule(cron: &str) -> String {
    let fields: Vec<_> = cron.split_whitespace().collect();
    let &[minute, hour, "*", "*", weekday] = fields.as_slice() else {
        return cron.into();
    };
    let interval = |field: &str, unit: &str| {
        let step: u8 = field.strip_prefix("*/")?.parse().ok()?;
        Some(if step == 1 {
            format!("Every {unit}")
        } else {
            format!("Every {step} {unit}s")
        })
    };
    if weekday == "*" {
        match (minute, hour) {
            ("*", "*") => return "Every minute".into(),
            ("0", "*") => return "Every hour".into(),
            (minute, "*") => {
                if let Some(label) = interval(minute, "minute") {
                    return label;
                }
                if let Ok(minute) = minute.parse::<u8>() {
                    return format!("Every hour at :{minute:02}");
                }
            }
            ("0", hour) => {
                if let Some(label) = interval(hour, "hour") {
                    return label;
                }
            }
            _ => {}
        }
    }
    let day = match weekday {
        "*" => "Every day",
        "1-5" => "Weekdays",
        "0" | "7" => "Every Sunday",
        "1" => "Every Monday",
        "2" => "Every Tuesday",
        "3" => "Every Wednesday",
        "4" => "Every Thursday",
        "5" => "Every Friday",
        "6" => "Every Saturday",
        _ => return cron.into(),
    };
    match (hour.parse::<u8>(), minute.parse::<u8>()) {
        (Ok(hour), Ok(minute)) => {
            let half = if hour < 12 { "AM" } else { "PM" };
            let hour = (hour + 11) % 12 + 1;
            format!("{day} at {hour}:{minute:02} {half}")
        }
        _ => cron.into(),
    }
}

pub(super) fn list(state: &mut State, now_ms: i64) -> ToolOutput {
    let now = now_ms.div_euclid(1000);
    let mut jobs = Vec::new();
    let mut lines = Vec::new();
    let enabled = state.enabled;
    let mut push = |id: &str,
                    cron: &str,
                    prompt: &str,
                    recurring: bool,
                    next: Option<i64>,
                    durable: bool| {
        let mut job = json!({"id":id,"cron":cron,"humanSchedule":human_schedule(cron),"prompt":prompt,"recurring":recurring});
        if !durable {
            job["durable"] = json!(false);
        }
        if let Some(next) = next.filter(|_| enabled) {
            job["nextFireAt"] = json!(next.max(now) * 1000);
        }
        let next = next.map_or_else(
            || "no upcoming run".into(),
            |next| format!("next run {}", cron::display(next.max(now))),
        );
        let scope = if durable { "project" } else { "session-only" };
        lines.push(format!("{id} {cron} {next} [{scope}]\n{prompt}"));
        jobs.push(job);
    };
    for (id, job) in &state.jobs {
        let (cron, recurring) = match &job.schedule {
            Schedule::Cron { cron, expires } => (cron.expression.clone(), expires.is_some()),
            Schedule::Wakeup(_) => (cron::one_shot(job.next), false),
        };
        push(id, &cron, &job.prompt, recurring, Some(job.next), false);
    }
    if let Some(project) = &mut state.project {
        project.refresh(true);
        for (id, job) in &project.jobs {
            push(
                id,
                &job.cron.expression,
                &job.prompt,
                job.recurring,
                job.next,
                true,
            );
        }
        if let Some(error) = &project.error {
            lines.push(format!("Cannot load project scheduled tasks: {error}"));
        }
    }
    if let Some(wakeup) = &state.mcp_wakeup {
        let cron = cron::daily_at(wakeup.scheduled_for / 1000);
        let mut job = json!({
            "id":wakeup.id, "cron":cron, "humanSchedule":human_schedule(&cron),
            "prompt":wakeup.prompt, "durable":false,
        });
        let next = wakeup.next_fire_at.max(now_ms as f64);
        if enabled {
            job["nextFireAt"] = if next.fract() == 0.0 {
                json!(next as i64)
            } else {
                json!(next)
            };
        }
        lines.push(format!(
            "{} {cron} next run {} [session-only]\n{}",
            wakeup.id,
            cron::display(next as i64 / 1000),
            wakeup.prompt,
        ));
        jobs.push(job);
    }
    if lines.is_empty() {
        lines.push("No scheduled tasks in this session.".into());
    }
    ToolOutput::ok(lines.join("\n")).with_response(json!({"jobs":jobs}))
}

pub(super) fn delete(state: &mut State, input: &Value) -> Result<ToolOutput, String> {
    let id = input["id"].as_str().ok_or("CronDelete requires an ID.")?;
    if state.mcp_wakeup.as_ref().is_some_and(|job| job.id == id) {
        state.mcp_wakeup = None;
        return Ok(ToolOutput::ok("").with_response(json!({"id":id,"endedLoopWakeup":true})));
    }
    if state.jobs.remove(id).is_none() {
        let project = state
            .project
            .as_mut()
            .ok_or("No scheduled task with that ID.")?;
        project.refresh(true);
        if !project.jobs.contains_key(id)
            || !project
                .delete(id)
                .map_err(|error| format!("Cannot delete project scheduled task: {error}"))?
        {
            return Err("No scheduled task with that ID.".into());
        }
    }
    Ok(ToolOutput::ok(format!("Cancelled scheduled task {id}.")).with_response(json!({"id":id})))
}
