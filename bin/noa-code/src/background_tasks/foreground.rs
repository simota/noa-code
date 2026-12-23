use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use noa_code_agent::{BUDGET_LIMIT_REACHED, Delegation, Interrupt};
use noa_code_core::ToolOutput;
use tokio::sync::Notify;

use super::{Event, ForegroundAgent, Job, MailState, Mailbox, Spawn, Tasks};

pub(crate) struct SubagentSlot(Arc<AtomicUsize>);

impl Drop for SubagentSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct ForegroundRun<'a> {
    tasks: &'a Tasks,
    job: Job,
    adopted: bool,
}

impl Drop for ForegroundRun<'_> {
    fn drop(&mut self) {
        self.tasks
            .0
            .data
            .lock()
            .expect("background tasks")
            .foreground_agents
            .remove(&self.job.id);
        if !self.adopted && self.job.backgrounded.load(Ordering::Acquire) {
            self.job.interrupt.request();
            self.tasks.finish(
                self.job.clone(),
                ToolOutput::error("Subagent stopped during backgrounding."),
                None,
            );
        }
    }
}

impl Tasks {
    pub(crate) fn enter_inline_subagent(
        &self,
        limit: Option<usize>,
    ) -> Result<SubagentSlot, ToolOutput> {
        let data = self.0.data.lock().expect("background tasks");
        if self.spend().exhausted() {
            return Err(ToolOutput::error(BUDGET_LIMIT_REACHED));
        }
        data.check_subagent_limit(limit, false)?;
        data.inline_subagents.fetch_add(1, Ordering::AcqRel);
        Ok(SubagentSlot(data.inline_subagents.clone()))
    }

    pub(crate) async fn run_foreground_agent(
        &self,
        spec: Spawn,
        parent: Option<Interrupt>,
        work: impl FnOnce(Job) -> Delegation,
    ) -> ToolOutput {
        let job = Job::agent(
            &spec,
            Mailbox {
                state: Mutex::new(MailState::open()),
                finished: Notify::new(),
                received: Notify::new(),
                inbox: None,
            },
            None,
            false,
        );
        let promote = Interrupt::default();
        {
            let mut data = self.0.data.lock().expect("background tasks");
            if self.spend().exhausted() {
                return ToolOutput::error(BUDGET_LIMIT_REACHED);
            }
            if data.running.contains_key(&spec.id) || data.foreground_agents.contains_key(&spec.id)
            {
                return ToolOutput::error("This subagent is already running.");
            }
            if let Err(error) = data.check_subagent_limit(spec.limit, false) {
                return error;
            }
            data.foreground_agents.insert(
                spec.id.clone(),
                ForegroundAgent {
                    job: job.clone(),
                    promote: promote.clone(),
                    depth: spec.depth,
                },
            );
        }
        let mut run = ForegroundRun {
            tasks: self,
            job: job.clone(),
            adopted: false,
        };
        let mut work = work(job.clone());
        let waiting = promote.until(&mut work);
        let outcome = match parent {
            Some(parent) => parent.until(waiting).await,
            None => Some(waiting.await),
        };
        match outcome {
            Some(Some(output)) => output,
            Some(None) => {
                self.start_worker(job, work, spec.transcript);
                run.adopted = true;
                ToolOutput::ok(format!(
                    "Subagent moved to the background.\nAgent ID: {}\nA completion notification will arrive when it finishes.",
                    spec.id
                ))
            }
            None => ToolOutput::error("The spawning turn was interrupted."),
        }
    }

    pub(crate) fn promote_foreground_agents(&self) -> bool {
        let mut data = self.0.data.lock().expect("background tasks");
        let agents = data
            .foreground_agents
            .values()
            .filter(|agent| !agent.job.backgrounded.load(Ordering::Acquire))
            .collect::<Vec<_>>();
        if agents.is_empty() || self.spend().exhausted() {
            return false;
        }
        let agents = agents
            .into_iter()
            .map(|agent| (agent.job.clone(), agent.promote.clone(), agent.depth))
            .collect::<Vec<_>>();
        for (job, promote, depth) in agents {
            data.events
                .push(Event::Started(job.background_start(depth)));
            job.backgrounded.store(true, Ordering::Release);
            data.running.insert(job.id.clone(), job);
            promote.request();
        }
        self.publish_subagent_activity(&data);
        drop(data);
        self.0.changed.notify_waiters();
        true
    }
}
