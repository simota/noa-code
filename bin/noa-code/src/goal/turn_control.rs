use std::sync::{Arc, Mutex};

use noa_code_agent::Interrupt;
use tokio::sync::Notify;

use super::command::{Command, command};
use super::progress::Progress;

#[derive(Clone)]
pub(crate) struct TurnControl {
    pub(super) clear: Option<Interrupt>,
    pub(super) input: Arc<Notify>,
    pub(super) progress: Arc<Mutex<Progress>>,
    pub(super) inactive_status: Arc<str>,
}

impl TurnControl {
    pub(crate) fn accept_clear(&self, text: &str) -> bool {
        let Some(clear) = self.clear.as_ref() else {
            return false;
        };
        if matches!(command(text), Some(Command::Clear))
            && self
                .progress
                .lock()
                .expect("goal progress")
                .condition
                .is_some()
        {
            clear.request();
            true
        } else {
            false
        }
    }

    pub(crate) fn status(&self) -> String {
        self.progress
            .lock()
            .expect("goal progress")
            .status()
            .unwrap_or_else(|| self.inactive_status.to_string())
    }

    pub(crate) fn clear_requested(&self) -> bool {
        self.clear.as_ref().is_some_and(Interrupt::requested)
    }

    pub(crate) fn input_queued(&self) {
        self.input.notify_one();
    }

    pub(crate) async fn wait_for_input(&self, has_input: impl Fn() -> bool) {
        while !has_input() {
            self.input.notified().await;
        }
    }
}

pub(crate) enum TurnControlMode {
    Interactive,
    StatusOnly,
}
