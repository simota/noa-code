use super::Scheduler;
use super::timing::epoch_now;

pub struct LoopTurn {
    pub(super) scheduler: Scheduler,
    pub(super) outcome: LoopOutcome,
}

impl LoopTurn {
    pub fn complete(&mut self) {
        self.outcome = LoopOutcome::Completed;
    }

    pub fn pause(&mut self) {
        self.outcome = LoopOutcome::Paused;
    }
}

impl Drop for LoopTurn {
    fn drop(&mut self) {
        if matches!(self.outcome, LoopOutcome::Paused) {
            return;
        }
        let scheduler = &self.scheduler.0;
        let mut state = scheduler.state.lock().expect("scheduled tasks");
        let Some(mut dynamic) = state.turn.take() else {
            return;
        };
        if matches!(self.outcome, LoopOutcome::Cancelled) {
            state.jobs.remove(&dynamic.id);
            scheduler.changed.notify_waiters();
        } else if state.keepalive
            && dynamic.iteration >= 2
            && !dynamic.kept_alive
            && !state.jobs.contains_key(&dynamic.id)
            && epoch_now() + 1200 < dynamic.expires
        {
            dynamic.kept_alive = true;
            state.add_wakeup(dynamic, epoch_now() + 1200);
            scheduler.changed.notify_waiters();
        }
    }
}

pub(super) enum LoopOutcome {
    Cancelled,
    Completed,
    Paused,
}
