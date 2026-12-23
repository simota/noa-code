use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noa_code_agent::{Interrupt, MessageLog, SessionContext, SessionJournal};
use noa_code_core::TokenUsage;

mod command;
mod evaluation;
mod idle;
mod progress;
mod status;
mod stop;
#[cfg(test)]
mod tests;
mod turn_control;

pub(crate) use command::{Command, command, starts_turn, validate};
pub(crate) use evaluation::Evaluator;
pub(crate) use status::{evaluation_title, notice, saved_status, status_of, work_prompt};
pub(crate) use turn_control::{TurnControl, TurnControlMode};

use progress::Progress;
use status::completed_status;

pub(crate) const EMPTY: &str = "No goal set.";

pub(crate) const UNAVAILABLE: &str = "/goal requires a trusted workspace with local hooks enabled.";

#[derive(Default)]
pub(crate) struct Session {
    progress: Arc<Mutex<Progress>>,
    evaluator: Option<Evaluator>,
    checkin_interval: Option<Duration>,
    interactive: bool,
    wakeup: Option<String>,
    turn_control: Option<TurnControl>,
}

impl Session {
    pub(crate) fn sync(&mut self, journal: &SessionJournal) {
        self.sync_condition(journal.context().goal.as_deref());
    }

    pub(crate) fn sync_condition(&mut self, condition: Option<&str>) {
        let mut progress = self.progress.lock().expect("goal progress");
        if progress.condition.as_deref() != condition {
            *progress = Progress {
                condition: condition.map(Arc::from),
                ..Progress::default()
            };
            self.wakeup = None;
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.progress
            .lock()
            .expect("goal progress")
            .condition
            .is_some()
    }

    pub(crate) fn started_at(&self) -> Option<Instant> {
        let progress = self.progress.lock().expect("goal progress");
        progress.condition.as_ref().map(|_| progress.started)
    }

    pub(crate) fn started_unix_ms(&self) -> Option<u64> {
        let progress = self.progress.lock().expect("goal progress");
        progress.condition.as_ref()?;
        progress.started_unix_ms
    }

    pub(crate) fn set(&mut self, journal: &mut SessionJournal, condition: &str) -> io::Result<()> {
        journal.set_goal(Some(condition))?;
        *self.progress.lock().expect("goal progress") = Progress {
            condition: Some(Arc::from(condition)),
            ..Progress::default()
        };
        self.wakeup = None;
        Ok(())
    }

    pub(crate) fn clear(&mut self, journal: Option<&mut dyn MessageLog>) -> io::Result<String> {
        let Some(condition) = self
            .progress
            .lock()
            .expect("goal progress")
            .condition
            .clone()
        else {
            return Ok(EMPTY.into());
        };
        let report = format!("Goal cleared: {}", crate::tui::safe_text(&condition));
        if let Some(journal) = journal {
            journal.clear_goal()?;
        }
        self.sync_condition(None);
        self.evaluator = None;
        Ok(report)
    }

    pub(crate) fn begin_turn_control(
        &mut self,
        mode: Option<TurnControlMode>,
        context: &SessionContext,
    ) -> Option<TurnControl> {
        self.turn_control = mode.map(|mode| TurnControl {
            clear: matches!(mode, TurnControlMode::Interactive).then(Interrupt::default),
            input: Arc::default(),
            progress: self.progress.clone(),
            inactive_status: completed_status(Some(context)).into(),
        });
        self.turn_control.clone()
    }

    pub(crate) fn clear_requested(&self) -> bool {
        self.turn_control()
            .is_some_and(TurnControl::clear_requested)
    }

    pub(crate) fn turn_control(&self) -> Option<&TurnControl> {
        self.turn_control
            .as_ref()
            .filter(|control| control.clear.is_some() && self.active())
    }

    pub(crate) fn status(&self, context: &SessionContext) -> String {
        self.progress
            .lock()
            .expect("goal progress")
            .status()
            .unwrap_or_else(|| saved_status(Some(context)))
    }

    pub(crate) fn record_tokens(&mut self, usage: &TokenUsage) {
        if self.evaluator.is_some() {
            self.progress
                .lock()
                .expect("goal progress")
                .record_tokens(usage);
        }
    }

    pub(crate) fn user_prompt(&mut self) {
        let mut progress = self.progress.lock().expect("goal progress");
        progress.idle_checkins = 0;
        progress.retry_at = None;
        progress.retries = 0;
    }

    pub(crate) fn prepare(&mut self, evaluator: Option<Evaluator>, seen: usize) {
        let mut progress = self.progress.lock().expect("goal progress");
        progress.retry_at = None;
        progress.seen = seen;
        progress.without_tools = 0;
        if evaluator.is_none() {
            progress.background_finished();
            self.wakeup = None;
        }
        self.evaluator = evaluator;
    }
}
