use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noa_code_agent::Interrupt;
use noa_code_core::ToolOutput;
use serde_json::Value;

use super::bridge::WorkflowBridge;
use super::run_state::{PauseGate, ReplayCache, RunState, WorkflowRun, format_workflow_completion};
use super::{
    AgentStatus, LARGE_WORKFLOW_DEFAULT_AGENTS, RunSnapshot, RunStatus, WorkflowAgentExecutor,
};
use crate::background_tasks;
use crate::js_sandbox::{SandboxLimits, parse_workflow_script, run_workflow_script};
use crate::workflows::{SizeGuideline, WorkflowRunner};

#[derive(Clone, Debug)]
pub(crate) struct LaunchOptions {
    pub script: String,
    pub script_path: Option<PathBuf>,
    pub args: Option<Value>,
    pub resume_from_run_id: Option<String>,
    pub max_concurrent: usize,
    pub prefix_stagger: Duration,
    pub size_guideline: SizeGuideline,
    pub size_guideline_explicit: bool,
    pub ultracode: bool,
    pub storage_dir: Option<PathBuf>,
    pub cwd: PathBuf,
    pub default_model: String,
    pub default_effort: String,
}

#[derive(Clone, Debug)]
pub(crate) struct LaunchedWorkflow {
    pub run_id: String,
    pub task_id: String,
    pub workflow_name: String,
    pub script_path: Option<PathBuf>,
}

struct RegistryInner {
    next_id: u64,
    order: Vec<String>,
    runs: BTreeMap<String, Arc<WorkflowRun>>,
}

#[derive(Clone)]
pub(crate) struct WorkflowRegistry {
    inner: Arc<Mutex<RegistryInner>>,
}

impl Default for WorkflowRegistry {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(RegistryInner {
                next_id: 1,
                order: Vec::new(),
                runs: BTreeMap::new(),
            })),
        }
    }
}

impl WorkflowRegistry {
    pub(crate) fn list(&self) -> Vec<RunSnapshot> {
        let inner = self.inner.lock().expect("workflow registry");
        inner
            .order
            .iter()
            .filter_map(|id| inner.runs.get(id))
            .map(|run| run.snapshot())
            .collect()
    }

    pub(crate) fn get(&self, id: &str) -> Option<RunSnapshot> {
        let inner = self.inner.lock().expect("workflow registry");
        let run = inner
            .runs
            .get(id)
            .or_else(|| inner.runs.values().find(|run| run.snapshot().task_id == id))?;
        Some(run.snapshot())
    }

    pub(crate) fn has_live_runs(&self) -> bool {
        let inner = self.inner.lock().expect("workflow registry");
        inner.runs.values().any(|run| {
            run.state
                .lock()
                .expect("workflow run state")
                .status
                .is_live()
        })
    }

    pub(crate) fn pause_run(&self, id: &str) -> Result<String, String> {
        let run = self.find_run(id)?;
        let mut state = run.state.lock().expect("workflow run state");
        if !state.status.is_live() {
            return Err(format!("Workflow `{}` is not running.", state.run_id));
        }
        run.pause.set_paused(true);
        state.status = RunStatus::Paused;
        Ok(format!(
            "Paused workflow {} ({}).",
            state.run_id, state.name
        ))
    }

    pub(crate) fn resume_run(&self, id: &str) -> Result<String, String> {
        let run = self.find_run(id)?;
        let mut state = run.state.lock().expect("workflow run state");
        if state.status != RunStatus::Paused {
            return Err(format!("Workflow `{}` is not paused.", state.run_id));
        }
        run.pause.set_paused(false);
        state.status = RunStatus::Running;
        Ok(format!(
            "Resumed workflow {} ({}).",
            state.run_id, state.name
        ))
    }

    pub(crate) fn toggle_pause(&self, id: &str) -> Result<String, String> {
        let run = self.find_run(id)?;
        if run.pause.is_paused() {
            self.resume_run(id)
        } else {
            self.pause_run(id)
        }
    }

    pub(crate) fn stop_run(&self, id: &str) -> Result<String, String> {
        let run = self.find_run(id)?;
        run.interrupt.request();
        run.pause.set_paused(false);
        let mut state = run.state.lock().expect("workflow run state");
        for controls in state.agent_controls.values() {
            controls.interrupt.request();
        }
        if state.status.is_live() {
            state.status = RunStatus::Stopped;
        }
        Ok(format!(
            "Stopped workflow {} ({}).",
            state.run_id, state.name
        ))
    }

    pub(crate) fn stop_agent(&self, run_id: &str, agent_id: &str) -> Result<String, String> {
        let run = self.find_run(run_id)?;
        let mut state = run.state.lock().expect("workflow run state");
        let Some(controls) = state.agent_controls.get(agent_id).cloned() else {
            return Err(format!(
                "Agent `{agent_id}` is not active in workflow `{}`.",
                state.run_id
            ));
        };
        controls.stopped_by_user.store(true, Ordering::SeqCst);
        controls.interrupt.request();
        if let Some(record) = state.agents.iter_mut().find(|a| a.id == agent_id) {
            record.status = AgentStatus::Failed;
            record.error = Some("Stopped by user".into());
        }
        Ok(format!(
            "Stopped agent {} in workflow {}.",
            agent_id, state.run_id
        ))
    }

    pub(crate) fn restart_agent(&self, run_id: &str, agent_id: &str) -> Result<String, String> {
        let run = self.find_run(run_id)?;
        let state = run.state.lock().expect("workflow run state");
        let Some(controls) = state.agent_controls.get(agent_id).cloned() else {
            return Err(format!(
                "Agent `{agent_id}` is not active in workflow `{}`.",
                state.run_id
            ));
        };
        controls.restart_requested.store(true, Ordering::SeqCst);
        controls.interrupt.request();
        Ok(format!(
            "Restarting agent {} in workflow {}.",
            agent_id, state.run_id
        ))
    }

    fn find_run(&self, id: &str) -> Result<Arc<WorkflowRun>, String> {
        let inner = self.inner.lock().expect("workflow registry");
        inner
            .runs
            .get(id)
            .or_else(|| inner.runs.values().find(|run| run.snapshot().task_id == id))
            .cloned()
            .ok_or_else(|| format!("Workflow run `{id}` was not found."))
    }

    pub(crate) fn start_run(
        &self,
        options: LaunchOptions,
        executor: Arc<dyn WorkflowAgentExecutor>,
        background: Option<&background_tasks::Tasks>,
    ) -> Result<LaunchedWorkflow, String> {
        let parsed = parse_workflow_script(&options.script)?;
        let replay_cache = self.replay_cache(options.resume_from_run_id.as_deref())?;
        let (run_id, task_id) = self.next_ids();
        let script_path = stored_script_path(&options, &run_id);
        let large_threshold_agents = large_threshold_agents(&options);

        let initial_phases = parsed.meta.phases.clone();
        let initial_phase = initial_phases
            .first()
            .cloned()
            .unwrap_or_else(|| "Default".into());

        let run = Arc::new(WorkflowRun {
            state: Mutex::new(RunState {
                run_id: run_id.clone(),
                task_id: task_id.clone(),
                name: parsed.meta.name.clone(),
                description: parsed.meta.description.clone(),
                script: options.script.clone(),
                script_path: script_path.clone(),
                status: RunStatus::Running,
                current_phase: initial_phase,
                phases: initial_phases,
                logs: Vec::new(),
                agents: Vec::new(),
                agent_controls: BTreeMap::new(),
                total_tokens: 0,
                large_workflow_warning: false,
                large_threshold_agents,
                ultracode: options.ultracode,
                result: None,
                error: None,
            }),
            interrupt: Interrupt::default(),
            pause: Arc::new(PauseGate::default()),
            replay: Mutex::new(replay_cache),
        });

        {
            let mut inner = self.inner.lock().expect("workflow registry");
            inner.order.push(run_id.clone());
            inner.runs.insert(run_id.clone(), run.clone());
        }

        let launched = LaunchedWorkflow {
            run_id: run_id.clone(),
            task_id: task_id.clone(),
            workflow_name: parsed.meta.name.clone(),
            script_path: script_path.clone(),
        };

        let bind = executor.bind_context();
        let max_concurrent_calls = options.max_concurrent.max(1);
        let runner = Arc::new(WorkflowRunner::new(
            options.max_concurrent,
            options.prefix_stagger,
        ));
        let bridge = Arc::new(WorkflowBridge {
            run: run.clone(),
            runner,
            executor,
            cwd: options.cwd,
            default_model: options.default_model,
            default_effort: options.default_effort,
        });
        let body = parsed.body;
        let meta = parsed.meta;
        let args = options.args;

        let run_for_stop = run.clone();
        let run_for_finish = run.clone();
        let drive = async move {
            let outcome = run_workflow_script(
                &body,
                &meta,
                args,
                bridge,
                Some(run.interrupt.clone()),
                SandboxLimits {
                    timeout: None,
                    max_concurrent_calls,
                    ..SandboxLimits::default()
                },
            )
            .await;
            finish_run(&run, outcome)
        };

        if let Some(tasks) = background {
            let spawn = background_tasks::Spawn {
                id: task_id,
                description: format!("Workflow: {}", launched.workflow_name),
                name: Some(launched.workflow_name.clone()),
                agent_type: "workflow".into(),
                ancestors: Vec::new(),
                depth: 1,
                limit: None,
                transcript: None,
                skill: None,
            };
            let started = tasks.launch(spawn, move |job| {
                bind(Box::pin(async move {
                    let watcher =
                        forward_interrupt(job.interrupt.clone(), run_for_stop.interrupt.clone());
                    let output = drive.await;
                    watcher.abort();
                    output
                }))
            });
            if started.is_error {
                let mut state = run_for_finish.state.lock().expect("workflow run state");
                state.status = RunStatus::Failed;
                state.error = Some(started.content.clone());
                return Err(format!(
                    "Workflow {} ({}) could not start: {}",
                    state.run_id, state.name, started.content
                ));
            }
        } else {
            tokio::spawn(bind(Box::pin(drive)));
        }

        Ok(launched)
    }

    fn replay_cache(&self, resume_from: Option<&str>) -> Result<Option<ReplayCache>, String> {
        let Some(prior_id) = resume_from else {
            return Ok(None);
        };
        let inner = self.inner.lock().expect("workflow registry");
        let Some(prior) = inner.runs.get(prior_id).cloned() else {
            return Err(format!(
                "nothing to resume: workflow run `{prior_id}` was not found in this session."
            ));
        };
        drop(inner);
        let prior_state = prior.state.lock().expect("workflow run state");
        if prior_state.has_active_agents() {
            return Err(format!(
                "Cannot relaunch workflow `{prior_id}` while agents from the previous run are still running."
            ));
        }
        Ok(Some(ReplayCache::from_records(prior_state.agents.clone())))
    }

    fn next_ids(&self) -> (String, String) {
        let mut inner = self.inner.lock().expect("workflow registry");
        let seq = inner.next_id;
        inner.next_id += 1;
        (format!("wf-{seq}"), format!("workflow-{seq}"))
    }
}

fn stored_script_path(options: &LaunchOptions, run_id: &str) -> Option<PathBuf> {
    if let Some(path) = options.script_path.clone() {
        return Some(path);
    }
    let dir = options.storage_dir.as_ref()?;
    let workflows_dir = dir.join("workflows");
    if fs::create_dir_all(&workflows_dir).is_err() {
        return None;
    }
    let file = workflows_dir.join(format!("{run_id}.js"));
    fs::write(&file, &options.script).is_ok().then_some(file)
}

fn large_threshold_agents(options: &LaunchOptions) -> Option<usize> {
    if options.size_guideline_explicit {
        match options.size_guideline {
            SizeGuideline::Unrestricted => None,
            SizeGuideline::Small => Some(5),
            SizeGuideline::Medium => Some(10),
            SizeGuideline::Large => Some(50),
        }
    } else {
        Some(LARGE_WORKFLOW_DEFAULT_AGENTS)
    }
}

fn finish_run(run: &WorkflowRun, outcome: Result<Value, String>) -> ToolOutput {
    let mut state = run.state.lock().expect("workflow run state");
    let stopped = run.interrupt.requested() || state.status == RunStatus::Stopped;
    for controls in state.agent_controls.values() {
        controls.interrupt.request();
    }
    for agent in &mut state.agents {
        if matches!(agent.status, AgentStatus::Running | AgentStatus::Queued) {
            agent.status = AgentStatus::Stopped;
        }
    }
    let output = match outcome {
        Ok(value) => {
            if !stopped {
                state.status = RunStatus::Completed;
            }
            state.result = Some(value.clone());
            let summary = format_workflow_completion(&state, &value);
            ToolOutput::ok(summary)
        }
        Err(_) if stopped => {
            state.status = RunStatus::Stopped;
            state.error = Some("Workflow stopped.".into());
            ToolOutput::error(format!(
                "Workflow {} ({}) stopped.",
                state.run_id, state.name
            ))
        }
        Err(error) => {
            state.status = RunStatus::Failed;
            state.error = Some(error.clone());
            ToolOutput::error(format!(
                "Workflow {} ({}) failed: {error}",
                state.run_id, state.name
            ))
        }
    };
    drop(state);
    run.interrupt.request();
    run.pause.set_paused(false);
    output
}

fn forward_interrupt(source: Interrupt, target: Interrupt) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while !source.requested() && !target.requested() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if source.requested() {
            target.request();
        }
    })
}
