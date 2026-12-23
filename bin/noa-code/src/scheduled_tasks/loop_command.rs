use std::io::{self, Read};
use std::path::PathBuf;
use std::time::SystemTime;

use noa_code_agent::ScheduledRun;
use serde_json::json;

use super::fired::Fired;
use super::loop_turn::{LoopOutcome, LoopTurn};
use super::state::{Dynamic, Schedule, new_id};
use super::timing::epoch_now;
use super::{AUTONOMOUS, DEFAULT_PROMPT, DYNAMIC, EXPIRY, Scheduler, command};
use crate::managed_sessions::random_session_id;

impl Scheduler {
    pub fn prepare_turn(
        &self,
        input: &str,
        fired: Option<&Fired>,
        slash_commands: bool,
    ) -> io::Result<(Option<LoopTurn>, Option<String>)> {
        let mut state = self.0.state.lock().expect("scheduled tasks");
        let (argument, turn) = match fired {
            Some(Fired {
                dynamic: Some(dynamic),
                ..
            }) => (dynamic.original.as_str(), Some(dynamic.clone())),
            Some(Fired {
                prompt,
                dynamic: None,
                ..
            }) if prompt == AUTONOMOUS => {
                return Ok((None, Some(default_prompt(&state.defaults))));
            }
            Some(_) => return Ok((None, None)),
            None if slash_commands && state.bundled_loop => match command(input) {
                Some(argument) => (argument, None),
                None => return Ok((None, None)),
            },
            None => return Ok((None, None)),
        };
        let (interval, prompt) = loop_interval(argument);
        if let Some(expression) = interval {
            let prompt = if prompt.is_empty() {
                AUTONOMOUS
            } else {
                prompt
            };
            return Ok((
                None,
                Some(format!(
                    "Register the user's recurring check with CronCreate using this input. Report the resulting job ID and actual cadence.\n{}",
                    json!({"cron":expression, "prompt":prompt, "recurring":true})
                )),
            ));
        }
        let prompt = if prompt.is_empty() {
            default_prompt(&state.defaults)
        } else {
            prompt.to_owned()
        };
        let dynamic = match turn {
            Some(dynamic) => dynamic,
            None => {
                state
                    .jobs
                    .retain(|_, job| !matches!(job.schedule, Schedule::Wakeup(_)));
                Dynamic {
                    id: new_id(&state)?,
                    expires: epoch_now() + EXPIRY,
                    original: argument.to_owned(),
                    iteration: 1,
                    kept_alive: false,
                }
            }
        };
        let original = if argument.is_empty() {
            DYNAMIC
        } else {
            argument
        };
        let instruction = format!(
            "Run this loop iteration now.\n{prompt}\n\nIf the task needs another check, use ScheduleWakeup with a delay from 60 to 3600 seconds, a short reason, a noop flag, and the original loop input {}. If the task is complete, use ScheduleWakeup with stop:true or finish without scheduling another iteration.",
            json!(original),
        );
        state.turn = Some(dynamic);
        Ok((
            Some(LoopTurn {
                scheduler: self.clone(),
                outcome: LoopOutcome::Cancelled,
            }),
            Some(instruction),
        ))
    }
}

pub fn usage_run(
    input: &str,
    fired: Option<&Fired>,
    loop_turn: Option<&LoopTurn>,
) -> io::Result<Option<ScheduledRun>> {
    let (prompt, cadence) = if let Some(fired) = fired {
        (fired.prompt.as_str(), fired.cadence.clone())
    } else if loop_turn.is_some() {
        (
            command(input).expect("new self-paced loop"),
            "Self-paced".into(),
        )
    } else {
        return Ok(None);
    };
    let prompt = match prompt {
        "" | AUTONOMOUS | DYNAMIC => DEFAULT_PROMPT,
        prompt => prompt,
    };
    Ok(Some(ScheduledRun {
        id: random_session_id()?.into(),
        prompt: prompt.to_owned(),
        cadence,
        unix_seconds: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    }))
}

pub(super) fn loop_interval(argument: &str) -> (Option<String>, &str) {
    if let Some(first) = argument.split_whitespace().next() {
        let (count, unit) = first.split_at(first.len() - first.chars().last().unwrap().len_utf8());
        if let Some(expression) = interval_cron(count, unit) {
            return (Some(expression), argument[first.len()..].trim());
        }
    }
    if let Some((prompt, tail)) = argument.rsplit_once(" every ") {
        let mut parts = tail.split_whitespace();
        if let (Some(count), Some(unit), None) = (parts.next(), parts.next(), parts.next())
            && let Some(expression) = interval_cron(count, unit)
        {
            return (Some(expression), prompt.trim());
        }
    }
    (None, argument)
}

fn interval_cron(count: &str, unit: &str) -> Option<String> {
    let count: u32 = count.parse().ok().filter(|count| *count > 0)?;
    let minutes = match unit {
        "s" | "second" | "seconds" => count.div_ceil(60),
        "m" | "minute" | "minutes" => count,
        "h" | "hour" | "hours" => count.saturating_mul(60),
        "d" | "day" | "days" => count.saturating_mul(1440),
        _ => return None,
    };
    let candidates = [
        1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30, 60, 120, 180, 240, 360, 480, 720, 1440,
    ];
    let closest = candidates
        .into_iter()
        .min_by_key(|&n| (minutes.abs_diff(n), std::cmp::Reverse(n)))?;
    Some(if minutes > 1440 {
        format!(
            "0 0 */{} * *",
            ((minutes.saturating_add(720)) / 1440).min(31)
        )
    } else {
        match closest {
            1 => "* * * * *".into(),
            2..=59 => format!("*/{closest} * * * *"),
            60 => "0 * * * *".into(),
            1440 => "0 0 * * *".into(),
            hours => format!("0 */{} * * *", hours / 60),
        }
    })
}

fn default_prompt(paths: &[(PathBuf, PathBuf)]) -> String {
    paths
        .iter()
        .find_map(|(root, path)| {
            let root = root.canonicalize().ok()?;
            let target = path.canonicalize().ok()?;
            if !target.starts_with(root) || !target.is_file() {
                return None;
            }
            let file = std::fs::File::open(target).ok()?;
            let mut bytes = Vec::new();
            file.take(25_000).read_to_end(&mut bytes).ok()?;
            let text = String::from_utf8_lossy(&bytes);
            (!text.trim().is_empty()).then(|| text.into_owned())
        })
        .unwrap_or_else(|| DEFAULT_PROMPT.into())
}
