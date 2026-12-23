use super::cron;
use super::durable;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_agent::SessionJournal;
use noa_code_core::Tool;
use noa_code_tools::{PermissionMode, PermissionRules, ProtectedPaths};
use serde_json::Value;

use super::Scheduler;
use super::fired::Fired;
use super::state::{Schedule, hook_job};
use super::timing::{epoch_now, recurring_next};
use super::tool::{Operation, ScheduleTool};

impl Scheduler {
    pub fn configure(
        &self,
        enabled: bool,
        bundled_loop: bool,
        keepalive: bool,
        defaults: Vec<(PathBuf, PathBuf)>,
    ) {
        let mut state = self.0.state.lock().expect("scheduled tasks");
        state.enabled = enabled;
        state.bundled_loop = enabled && bundled_loop;
        state.keepalive = keepalive;
        state.defaults = defaults;
    }

    pub fn configure_project(
        &self,
        root: &Path,
        cwd: &Path,
        mode: PermissionMode,
        rules: Arc<PermissionRules>,
        protected: ProtectedPaths,
    ) {
        let mut state = self.0.state.lock().expect("scheduled tasks");
        let mut store =
            durable::Store::new(root, cwd.to_owned(), mode, rules, protected, epoch_now());
        store.refresh(true);
        state.project = Some(store);
    }

    pub fn tools(&self) -> impl Iterator<Item = Box<dyn Tool>> {
        self.tools_with_wakeup(Operation::Wakeup)
    }

    pub(crate) fn mcp_tools(&self) -> impl Iterator<Item = Box<dyn Tool>> {
        self.tools_with_wakeup(Operation::McpWakeup)
    }

    fn tools_with_wakeup(&self, wakeup: Operation) -> impl Iterator<Item = Box<dyn Tool>> {
        [
            Operation::Create,
            Operation::List,
            Operation::Delete,
            wakeup,
        ]
        .into_iter()
        .map(|operation| Box::new(ScheduleTool(self.clone(), operation)) as Box<dyn Tool>)
    }

    pub fn clear(&self) {
        let mut state = self.0.state.lock().expect("scheduled tasks");
        state.jobs.clear();
        state.turn = None;
        state.mcp_wakeup = None;
        self.0.changed.notify_waiters();
    }

    pub fn cancel_wakeup(&self, journal: Option<&mut SessionJournal>) -> io::Result<bool> {
        let mut state = self.0.state.lock().expect("scheduled tasks");
        if state.turn.is_some()
            || !state
                .jobs
                .values()
                .any(|job| matches!(job.schedule, Schedule::Wakeup(_)))
        {
            return Ok(false);
        }
        if let Some(journal) = journal {
            journal.record_scheduled_tasks(state.snapshot(false))?;
        }
        state
            .jobs
            .retain(|_, job| !matches!(job.schedule, Schedule::Wakeup(_)));
        self.0.changed.notify_waiters();
        Ok(true)
    }

    pub(super) fn deadline(&self, only_wakeup: bool) -> Option<i64> {
        let mut state = self.0.state.lock().expect("scheduled tasks");
        if !state.enabled {
            return None;
        }
        let project = if only_wakeup {
            None
        } else {
            state.project.as_mut().and_then(|project| {
                project.refresh(false);
                project.next().map(|(_, next)| next)
            })
        };
        state
            .jobs
            .values()
            .filter(|job| !only_wakeup || matches!(job.schedule, Schedule::Wakeup(_)))
            .map(|job| job.next)
            .chain(project)
            .min()
    }

    pub fn has_jobs(&self) -> bool {
        self.deadline(false).is_some()
    }

    pub fn watching_project(&self) -> bool {
        let state = self.0.state.lock().expect("scheduled tasks");
        state.enabled && state.project.is_some()
    }

    pub fn hook_jobs(&self) -> Vec<Value> {
        let mut state = self.0.state.lock().expect("scheduled tasks");
        let project = state.project.as_mut().map(|project| {
            project.refresh(false);
            project
                .jobs
                .iter()
                .filter(|(_, job)| job.next.is_some())
                .map(|(id, job)| hook_job(id, &job.cron.expression, &job.prompt, job.recurring))
                .collect::<Vec<_>>()
        });
        state
            .jobs
            .iter()
            .map(|(id, job)| {
                let (cron, recurring) = match &job.schedule {
                    Schedule::Cron { cron, expires } => {
                        (cron.expression.clone(), expires.is_some())
                    }
                    Schedule::Wakeup(_) => (cron::one_shot(job.next), false),
                };
                hook_job(id, &cron, &job.prompt, recurring)
            })
            .chain(project.into_iter().flatten())
            .collect()
    }

    pub fn has_wakeup(&self) -> bool {
        self.deadline(true).is_some()
    }

    pub fn ready(&self, only_wakeup: bool) -> bool {
        self.deadline(only_wakeup)
            .is_some_and(|deadline| epoch_now() >= deadline)
    }

    pub async fn wait_ready(&self, only_wakeup: bool) {
        loop {
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let wait = self
                .deadline(only_wakeup)
                .map(|deadline| deadline - epoch_now());
            if wait.is_some_and(|remaining| remaining <= 0) {
                return;
            }
            if wait.is_some() || !only_wakeup && self.watching_project() {
                tokio::select! {
                    () = changed => {},
                    () = tokio::time::sleep(durable::REFRESH_INTERVAL) => {},
                }
            } else {
                changed.await;
            }
        }
    }

    pub fn pop(&self, only_wakeup: bool) -> Option<Fired> {
        self.pop_at(epoch_now(), only_wakeup)
    }

    pub(super) fn pop_at(&self, now: i64, only_wakeup: bool) -> Option<Fired> {
        let mut state = self.0.state.lock().expect("scheduled tasks");
        if !state.enabled {
            return None;
        }
        let local = state
            .jobs
            .iter()
            .filter(|(_, job)| job.next <= now)
            .filter(|(_, job)| !only_wakeup || matches!(job.schedule, Schedule::Wakeup(_)))
            .min_by_key(|(_, job)| job.next)
            .map(|(id, job)| (id.clone(), job.next));
        if !only_wakeup && let Some(project) = &mut state.project {
            project.refresh(false);
            if let Some((id, due)) = project.next().map(|(id, next)| (id.to_owned(), next))
                && due <= now
                && local.as_ref().is_none_or(|(_, next)| due < *next)
                && let Some(fired) = project.claim(&id, now)
            {
                return Some(fired);
            }
        }
        let (id, _) = local?;
        let mut job = state.jobs.remove(&id).expect("due scheduled task");
        let dynamic = match &mut job.schedule {
            Schedule::Cron { cron, expires } => {
                let fired = Fired::cron(job.prompt.clone(), cron, expires.is_some());
                if expires.is_some_and(|expires| now < expires)
                    && let Some(next) = recurring_next(cron, &id, job.next, now)
                {
                    job.next = next;
                    state.jobs.insert(id, job);
                }
                return Some(fired);
            }
            Schedule::Wakeup(dynamic) => {
                dynamic.iteration += 1;
                dynamic.clone()
            }
        };
        Some(Fired {
            prompt: job.prompt,
            dynamic: Some(dynamic),
            cadence: "Self-paced".into(),
        })
    }
}
