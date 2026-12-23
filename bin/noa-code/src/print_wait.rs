use std::io;

use noa_code_agent::MessageLog;
use noa_code_core::StopReason;
use noa_code_tools::Approval;

use crate::conversation::record_background_context;
use crate::runtime::Terminal;
use crate::{background_tasks, sessions, tui};

#[cfg(test)]
mod tests;

pub(crate) struct PrintWait {
    pub(crate) ceiling: Option<std::time::Duration>,
    pub(crate) show_notice: bool,
    pub(crate) allow_wakeup: bool,
    pub(crate) checkin: std::sync::Mutex<Option<background_tasks::WorkerCheckinSchedule>>,
}

impl PrintWait {
    pub(crate) async fn next_turn(
        &self,
        terminal: &mut Terminal,
        state: &mut sessions::ConversationState,
        approve: Approval,
    ) -> io::Result<bool> {
        use background_tasks::PrintWork;
        use tokio::time::Instant;

        if state.history.1 != Some(StopReason::EndTurn) {
            return Ok(false);
        }
        async fn wait_until(deadline: Option<Instant>) {
            match deadline {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        }
        enum Wake {
            Activity,
            Ceiling,
            Notice,
            Checkin,
        }
        let background = terminal.background.clone();
        let started = Instant::now();
        let deadline = self.ceiling.map(|ceiling| started + ceiling);
        let mut notice = self
            .show_notice
            .then(|| started + std::time::Duration::from_secs(5));
        let mut checkin_deadline = {
            let mut guard = self.checkin.lock().expect("worker checkin");
            if let Some(schedule) = guard.as_mut() {
                if background.has_live_agent_or_workflow_work() {
                    Some(started + schedule.next_wait())
                } else {
                    schedule.reset();
                    None
                }
            } else {
                None
            }
        };
        loop {
            if background.spend().exhausted() {
                return Ok(false);
            }
            record_background_context(terminal, state)?;
            let schedules = background.schedules();
            if self.allow_wakeup && schedules.ready(true) {
                return Ok(true);
            }
            let pending_wakeup = self.allow_wakeup && schedules.has_wakeup();
            let main_shell = match background.print_work() {
                PrintWork::Ready => return Ok(true),
                PrintWork::Done if pending_wakeup => false,
                PrintWork::Done => return Ok(false),
                PrintWork::Waiting { main_shell } => main_shell,
            };
            let wake = background
                .serve(approve, false, true, async {
                    tokio::select! {
                        biased;
                        _ = background.wait_for_activity(Some(&StopReason::EndTurn)) => Wake::Activity,
                        _ = schedules.wait_ready(true), if self.allow_wakeup => Wake::Activity,
                        _ = wait_until(checkin_deadline), if checkin_deadline.is_some() => Wake::Checkin,
                        _ = wait_until(deadline.filter(|_| !main_shell && !pending_wakeup)) => Wake::Ceiling,
                        _ = wait_until(notice) => Wake::Notice,
                    }
                })
                .await;
            match wake {
                Wake::Activity => {}
                Wake::Checkin => {
                    let reminder = self
                        .checkin
                        .lock()
                        .expect("worker checkin")
                        .as_ref()
                        .and_then(|schedule| schedule.reminder_for(&background));
                    checkin_deadline = None;
                    if let Some(reminder) = reminder {
                        let message = noa_code_core::Message {
                            role: noa_code_core::Role::User,
                            blocks: vec![noa_code_core::Block::ModelContext(reminder)],
                        };
                        state.journal.append(&message, state.history.1.as_ref())?;
                        state.history.0.push(message);
                        return Ok(true);
                    }
                }
                Wake::Ceiling => {
                    terminal.finish_background().await;
                    return Ok(false);
                }
                Wake::Notice => {
                    notice = None;
                    let mut labels = background.print_work_labels();
                    if pending_wakeup {
                        labels.push("loop wakeup".into());
                    }
                    if !labels.is_empty() {
                        eprintln!(
                            "Waiting for background work to finish ({})",
                            tui::safe_text(&labels.join(", ")),
                        );
                    }
                }
            }
        }
    }
}
