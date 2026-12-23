use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

mod cron;
mod cron_tools;
mod durable;
mod fired;
mod loop_command;
mod loop_turn;
mod persistence;
mod scheduler;
mod state;
#[cfg(test)]
mod tests;
mod timing;
mod tool;
mod wakeup;

pub(crate) use cron::Cron;
pub use fired::Fired;
pub use loop_command::usage_run;
pub use loop_turn::LoopTurn;

use state::State;
use timing::{next_cron, recurring_next};

const EXPIRY: i64 = 30 * 86_400;

const MAX_TASKS: usize = 50;

const DEFAULT_PROMPT: &str = "Continue unfinished work in this conversation. If there is none, check the current branch's pull request, CI and review comments. If nothing needs attention, look for a small maintenance improvement or say there is nothing to do. Follow the session's existing permissions and summarize what changed.";

const AUTONOMOUS: &str = "<<autonomous-loop>>";

const DYNAMIC: &str = "<<autonomous-loop-dynamic>>";

pub(crate) const WAKEUP_TOOL: &str = "ScheduleWakeup";

#[derive(Clone, Default)]
pub struct Scheduler(Arc<Inner>);

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    changed: Notify,
}

pub fn command(text: &str) -> Option<&str> {
    let (name, argument) = crate::tui::split_command(text);
    matches!(name, "/loop" | "/proactive").then_some(argument)
}

pub fn can_fire(stop: Option<&noa_code_core::StopReason>) -> bool {
    use noa_code_core::StopReason;
    !matches!(
        stop,
        Some(StopReason::ToolUse | StopReason::ContextExceeded)
    ) && !stop.is_some_and(|stop| {
        noa_code_agent::is_deferred(stop) || noa_code_agent::is_conversation_ended(stop)
    })
}
