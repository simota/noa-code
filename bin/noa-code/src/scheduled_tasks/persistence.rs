use super::Cron;
use serde_json::Value;

use super::loop_turn::{LoopOutcome, LoopTurn};
use super::state::{Dynamic, Job, Schedule, valid_job_id};
use super::timing::{epoch_now, next_cron};
use super::{MAX_TASKS, Scheduler};

#[derive(Clone, Copy)]
pub(super) enum Restore {
    Resume,
    Background { handoff: bool, paused_turn: bool },
}

impl Scheduler {
    pub fn snapshot(&self, include_loop: bool) -> Vec<Value> {
        self.0
            .state
            .lock()
            .expect("scheduled tasks")
            .snapshot(include_loop)
    }

    pub fn restore(&self, tasks: &[Value]) {
        self.restore_at(tasks, epoch_now(), Restore::Resume);
    }

    pub fn restore_background(&self, tasks: &[Value], handoff: bool, paused_turn: bool) -> bool {
        self.restore_at(
            tasks,
            epoch_now(),
            Restore::Background {
                handoff,
                paused_turn,
            },
        )
    }

    pub(super) fn restore_at(&self, tasks: &[Value], now: i64, source: Restore) -> bool {
        let mut state = self.0.state.lock().expect("scheduled tasks");
        let live = matches!(source, Restore::Background { handoff: true, .. });
        let wakeups = state.bundled_loop && matches!(source, Restore::Background { .. });
        state.jobs = tasks
            .iter()
            .filter_map(|task| {
                let id = task["id"].as_str().filter(|id| valid_job_id(id))?;
                let cron = Cron::parse(task["cron"].as_str()?).ok()?;
                let expires = task["expires"].as_i64();
                let next = match (live, expires) {
                    (true, _) => task["next"].as_i64().filter(|next| *next > 0)?,
                    (false, Some(expiry)) if expiry <= now => return None,
                    (false, Some(_)) => next_cron(&cron, id, now, true)?,
                    (false, None) => task["next"].as_i64().filter(|next| *next > now)?,
                };
                Some((
                    id.to_owned(),
                    Job {
                        next,
                        prompt: task["prompt"].as_str()?.to_owned(),
                        schedule: Schedule::Cron { cron, expires },
                    },
                ))
            })
            .take(MAX_TASKS)
            .collect();
        state.turn = None;
        let mut missed = false;
        if wakeups {
            if let Some((dynamic, next)) = tasks.iter().find_map(|task| {
                Some((
                    Dynamic::from_record(task.get("wakeup")?)?,
                    task["next"].as_i64().filter(|next| *next > 0)?,
                ))
            }) {
                if !live && next <= now {
                    missed = true;
                } else if next <= dynamic.expires
                    && now <= dynamic.expires
                    && state.jobs.len() < MAX_TASKS
                {
                    state.add_wakeup(dynamic, next);
                }
            }
            if matches!(
                source,
                Restore::Background {
                    paused_turn: true,
                    ..
                }
            ) {
                state.turn = tasks
                    .iter()
                    .find_map(|task| Dynamic::from_record(task.get("loop_turn")?));
            }
        }
        self.0.changed.notify_waiters();
        missed
    }

    pub fn resume_turn(&self) -> Option<LoopTurn> {
        let state = self.0.state.lock().expect("scheduled tasks");
        state.turn.as_ref().map(|_| LoopTurn {
            scheduler: self.clone(),
            outcome: LoopOutcome::Cancelled,
        })
    }
}
