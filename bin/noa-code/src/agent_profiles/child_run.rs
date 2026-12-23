use std::sync::Arc;

use futures_util::future::BoxFuture;
use noa_code_agent::{
    Agent, AgentTurn, Interrupt, MessageLog, Observer, Outcome, SessionJournal, response_text,
};
use noa_code_core::{AdvisorPairing, Block, Message, ModelError, Role, StopReason};
use noa_code_tools::SkillShellRuntime;

use crate::managed_sessions::random_session_id;
use crate::{background_tasks, model_worker, runtime, sdk_file, sdk_hooks, settings};

use super::child_skill::ChildSkillModel;
use super::observer::QuietAgent;
use super::stall;
use super::{SKILL_EFFORT, SkillEffortSource};

pub(super) async fn run_child(
    agent: &Agent,
    task: &str,
    (id, kind): (Option<&str>, &str),
    history: runtime::History,
    observer: QuietAgent,
    journal: Option<&mut SessionJournal>,
) -> Result<Outcome, ModelError> {
    run_child_from(agent, Some(task), (id, kind), history, observer, journal).await
}

pub(super) async fn run_child_from(
    agent: &Agent,
    task: Option<&str>,
    (id, kind): (Option<&str>, &str),
    history: runtime::History,
    mut observer: QuietAgent,
    journal: Option<&mut SessionJournal>,
) -> Result<Outcome, ModelError> {
    if let Some(job) = &observer.job {
        job.seed_transcript(&history.0);
    }
    let live = observer
        .job
        .as_ref()
        .and_then(background_tasks::Job::transcript)
        .cloned();
    let id = id.or_else(|| observer.job.as_ref().map(|job| job.id.as_str()));
    let id = id
        .map_or_else(random_session_id, |id| Ok(id.to_owned()))
        .map_err(|error| ModelError::Protocol(format!("Cannot assign a subagent ID: {error}")))?;
    let scope = observer.tasks.child_shell_scope(&id, observer.job.as_ref());
    background_tasks::CHILD_SHELL.sync_scope(scope.owner(), || {
        for shell in std::mem::take(&mut observer.carried_shells) {
            observer.tasks.receive_shell(shell);
        }
    });
    let shutdown = observer.shutdown.clone();
    let record = shutdown
        .as_ref()
        .zip(journal.as_deref().and_then(SessionJournal::path))
        .and_then(|(shutdown, path)| shutdown.begin(path));
    let read_state = observer.read_state.clone();
    let model = agent
        .client
        .selected_for_request()
        .map(|(model, _)| model)
        .or_else(|| agent.fallback.as_ref().map(|chain| chain.primary.as_str()));
    if let Some(transcript) = &mut observer.subagent_transcript
        && let Some(model) = model
    {
        transcript.model = model.to_owned();
    }
    read_state.set_implicit_reads(model.is_some_and(sdk_file::allows_implicit_read));
    read_state.set_read_tool_available(
        agent
            .tools
            .iter()
            .any(|tool| tool.spec().name == "read" && tool.available()),
    );
    let memory = observer.memory.clone();
    let stall = observer.stall.clone();
    let turn: BoxFuture<'_, Result<Outcome, ModelError>> = Box::pin(run_child_turns(
        agent,
        task,
        (&id, kind),
        history,
        observer,
        journal,
    ));
    let work = background_tasks::CHILD_SHELL.scope(
        scope.owner(),
        noa_code_tools::hooks::with_bash_activity(
            record.as_ref().map(|turn| turn.activity.clone()),
            Box::pin(noa_code_tools::with_read_state(
                Some(read_state),
                noa_code_tools::without_permission_prompt(
                    noa_code_tools::hooks::without_tool_approval(
                        noa_code_tools::memory::with_directory(memory, turn),
                    ),
                ),
            )),
        ),
    );
    let work = async {
        tokio::select! {
            outcome = work => outcome,
            limit = stall.stalled() => Err(ModelError::Protocol(format!(
                "The subagent stalled: no progress from the model for {} seconds ({})",
                limit.as_secs(),
                stall::STALL_TIMEOUT_ENV
            ))),
        }
    };
    let outcome = match &shutdown {
        Some(shutdown) => shutdown
            .until_terminated(work)
            .await
            .unwrap_or_else(|| Err(ModelError::Protocol("The session received SIGTERM.".into()))),
        None => work.await,
    };
    if let Some(live) = &live {
        live.advisor_activity(None);
    }
    scope
        .finish(
            outcome
                .as_ref()
                .is_ok_and(|outcome| outcome.stop == StopReason::EndTurn),
        )
        .await;
    outcome
}

async fn run_child_turns(
    agent: &Agent,
    task: Option<&str>,
    (id, kind): (&str, &str),
    (mut history, mut stop): runtime::History,
    mut observer: QuietAgent,
    mut journal: Option<&mut SessionJournal>,
) -> Result<Outcome, ModelError> {
    use model_worker::ConversationStep;

    attach_child_hooks(agent, task, (id, kind), journal.as_deref(), &mut observer)?;
    let mut turn = agent.turn();
    let skill_shell = child_skill_shell(agent, &mut observer);
    let resuming = stop == Some(StopReason::Continue)
        && journal
            .as_deref()
            .and_then(MessageLog::paused_turn_requests)
            .is_some();
    let skill_model = observer.skill_model.clone();
    let advisor = skill_model
        .as_ref()
        .and_then(|model| model.advisor_pairing.as_ref());
    if let Some(advisor) = advisor
        && journal
            .as_deref()
            .is_some_and(|journal| journal.context().advisor_pairing_rejected)
    {
        advisor.restore_rejection();
    }
    let skill_effort_source = skill_model.as_ref().map(ChildSkillModel::effort_source);
    if resuming && let Some(model) = &skill_model {
        let effort = journal.as_deref().and_then(SessionJournal::turn_effort);
        model.use_effort(effort.as_deref());
    }
    let carried_idle = task.is_none()
        && stop == Some(StopReason::EndTurn)
        && observer
            .job
            .as_ref()
            .is_some_and(background_tasks::Job::is_teammate);
    let mut followup_after_resume = task.filter(|_| resuming);
    let mut input = Vec::new();
    if !resuming
        && !carried_idle
        && stop != Some(StopReason::ContextExceeded)
        && let Some(hooks) = &observer.hooks
    {
        let interrupt = observer.interrupt();
        let compaction = journal.as_deref().and_then(SessionJournal::compaction);
        input = hooks
            .subagent_start(&history, compaction, interrupt.as_ref())
            .await;
        if interrupt.as_ref().is_some_and(Interrupt::requested) {
            return Ok(Outcome::interrupted(history));
        }
    }
    let worker = observer.conversation_worker.clone();
    let mut input = if carried_idle {
        let outcome = Outcome {
            stop: StopReason::EndTurn,
            final_text: history
                .iter()
                .rev()
                .find(|message| message.role == Role::Assistant)
                .map_or_else(String::new, |message| response_text(&message.blocks)),
            messages: history,
        };
        match wait_for_child(&observer, outcome).await {
            Ok((outcome, followup)) => {
                let input = wake_child(worker.as_ref(), &outcome, followup).await?;
                history = outcome.messages;
                Some(input)
            }
            Err(outcome) => return Ok(outcome),
        }
    } else if resuming {
        None
    } else {
        let task =
            task.ok_or_else(|| ModelError::Protocol("Missing subagent turn checkpoint".into()))?;
        input.push(Block::Text(task.into()));
        Some(input)
    };
    observer.turn_driver = worker.as_ref().map(model_worker::Client::turn_driver);
    loop {
        if let Some(job) = &observer.job {
            observer.tasks.teammate_turn_started(job);
        }
        if input.is_some()
            && let Some(model) = &skill_model
        {
            model.use_effort(None);
        }
        let outcome = run_skill_turn(
            &mut turn,
            (input, history, stop),
            &mut observer,
            journal.as_deref_mut(),
            &skill_shell,
            skill_model.as_ref(),
            skill_effort_source.clone(),
        )
        .await;
        if let Some(journal) = journal.as_deref_mut()
            && advisor.is_some_and(AdvisorPairing::rejected)
        {
            journal
                .record_advisor_pairing_rejection()
                .map_err(|error| {
                    ModelError::Protocol(format!(
                        "cannot save subagent Advisor pairing state: {error}"
                    ))
                })?;
        }
        let outcome = outcome?;
        if outcome.stop == StopReason::Continue
            && journal
                .as_deref()
                .and_then(MessageLog::paused_turn_requests)
                .is_some()
            && observer.handoff.is_some()
        {
            match settle_child_handoff(&observer).await {
                Some(true) => return Ok(outcome),
                None => return Ok(Outcome::interrupted(outcome.messages)),
                Some(false) => (),
            }
            input = None;
            history = outcome.messages;
            stop = Some(outcome.stop);
            continue;
        }
        if outcome.stop != StopReason::EndTurn
            || observer
                .interrupt()
                .is_some_and(|interrupt| interrupt.requested())
        {
            return Ok(outcome);
        }
        if let Some(task) = followup_after_resume.take() {
            input = Some(vec![Block::Text(task.into())]);
            history = outcome.messages;
            stop = Some(outcome.stop);
            continue;
        }
        let ending = observer
            .job
            .as_ref()
            .is_some_and(background_tasks::Job::is_shutting_down);
        let report = if let Some(worker) = &worker {
            match worker.complete_turn(&outcome, ending).await? {
                ConversationStep::Finished(completion) => {
                    return Ok(completion.with_history(outcome.messages));
                }
                ConversationStep::Idle(report) => Some(report),
                ConversationStep::Turn { .. } => return Err(invalid_teammate_step()),
            }
        } else if ending {
            return Ok(outcome);
        } else {
            None
        };
        if let Some(job) = &observer.job {
            observer
                .tasks
                .teammate_idle(job, report.as_deref().unwrap_or(&outcome.final_text));
        }
        let (outcome, followup) = match wait_for_child(&observer, outcome).await {
            Ok(next) => next,
            Err(done) => return Ok(done),
        };
        input = Some(wake_child(worker.as_ref(), &outcome, followup).await?);
        history = outcome.messages;
        stop = Some(outcome.stop);
    }
}

async fn run_skill_turn(
    turn: &mut AgentTurn<'_>,
    (input, history, stop): (Option<Vec<Block>>, Vec<Message>, Option<StopReason>),
    observer: &mut QuietAgent,
    journal: Option<&mut SessionJournal>,
    skill_shell: &SkillShellRuntime,
    skill_model: Option<&ChildSkillModel>,
    skill_effort_source: Option<SkillEffortSource>,
) -> Result<Outcome, ModelError> {
    let (effort_tx, effort_requests) = tokio::sync::mpsc::channel(1);
    let mut turn_shell = skill_shell.clone();
    turn_shell.effort_requests = skill_model.map(|_| effort_tx);
    let record_effort = journal
        .as_deref()
        .map(SessionJournal::working_model_recorder);
    let turn_work = Box::pin(turn.run_from_blocks(
        input,
        history,
        stop,
        observer,
        journal.map(|journal| journal as &mut dyn MessageLog),
    ));
    let work = SKILL_EFFORT.scope(
        skill_effort_source,
        noa_code_tools::hooks::with_shell_directory(
            None,
            noa_code_tools::with_skill_shell_runtime(turn_shell, turn_work),
        ),
    );
    if let Some(model) = skill_model {
        noa_code_tools::with_skill_effort_requests(
            effort_requests,
            |level| {
                if settings::EFFORTS.contains(&level) {
                    if let Some(record) = &record_effort {
                        record(&model.model, &model.effort, Some(level))?;
                    }
                    model.use_effort(Some(level));
                }
                Ok(())
            },
            |level, fork_model| model.expand_effort(level, fork_model),
            work,
        )
        .await
    } else {
        work.await
    }
}

fn attach_child_hooks(
    agent: &Agent,
    task: Option<&str>,
    (id, kind): (&str, &str),
    journal: Option<&SessionJournal>,
    observer: &mut QuietAgent,
) -> Result<(), ModelError> {
    observer.usage_agent = Some(kind.to_owned());
    let profile_hooks = std::mem::take(&mut observer.profile_hooks);
    observer.hooks = sdk_hooks::active_tool_hooks()
        .map(|hooks| {
            let transcript = journal.and_then(SessionJournal::path);
            hooks.for_subagent(
                Some(id),
                kind,
                &agent.cx.cwd,
                transcript,
                observer.plan,
                profile_hooks,
            )
        })
        .transpose()
        .map_err(|error| {
            ModelError::Protocol(format!("Cannot assign a subagent hook ID: {error}"))
        })?;
    if let Some(hooks) = &mut observer.hooks {
        hooks.set_permission_tool_inventory(&observer.usage_mcp);
        if let Some(transcript) = &observer.subagent_transcript {
            hooks.set_subagent_output(Some(transcript.output.clone()));
        }
    }
    if let Some(transcript) = &mut observer.subagent_transcript {
        transcript.agent_id = id.to_owned();
        transcript.set_initial_prompt(task);
    }
    Ok(())
}

fn child_skill_shell(agent: &Agent, observer: &mut QuietAgent) -> SkillShellRuntime {
    let register_skill_hooks = observer
        .hooks
        .as_ref()
        .map(sdk_hooks::ToolHooks::skill_hook_registrar);
    let mut skill_shell = std::mem::take(&mut observer.skill_shell);
    let bash_tool = agent
        .tools
        .iter()
        .find(|tool| tool.spec().name.eq_ignore_ascii_case("bash"))
        .and_then(|tool| tool.shared_tool());
    skill_shell.bash = skill_shell
        .bash
        .zip(bash_tool)
        .map(|(bash, tool)| bash.with_availability(move || tool.available()));
    skill_shell.guard = observer
        .hooks
        .as_ref()
        .cloned()
        .map(|hooks| Arc::new(hooks) as Arc<dyn noa_code_tools::SkillShellGuard>);
    skill_shell.register_hooks = register_skill_hooks.clone();
    if let Some(register) = &register_skill_hooks {
        for hooks in noa_code_tools::active_skill_hooks() {
            register(&hooks);
        }
    }
    skill_shell
}

fn invalid_teammate_step() -> ModelError {
    ModelError::Protocol("Unexpected teammate conversation transition.".into())
}

async fn wake_child(
    worker: Option<&model_worker::Client>,
    outcome: &Outcome,
    followup: model_worker::Followup,
) -> Result<Vec<Block>, ModelError> {
    let Some(worker) = worker else {
        return Ok(followup.input);
    };
    match worker.wake(outcome, Some(followup)).await? {
        model_worker::ConversationStep::Turn { input, stop } if stop == outcome.stop => Ok(input),
        _ => Err(invalid_teammate_step()),
    }
}

async fn settle_child_handoff(observer: &QuietAgent) -> Option<bool> {
    let (control, store) = observer.handoff.as_ref().expect("subagent handoff");
    let job = observer.job.as_ref().expect("background subagent");
    let frozen = control.requested() && observer.tasks.freeze_handoff_mailbox(job);
    let ready = frozen && store.save_read_state(&job.id, &observer.read_state).is_ok();
    let decision = job.interrupt.until(control.settle(ready)).await;
    if frozen && decision == Some(false) {
        observer.tasks.reopen_handoff_mailbox(job);
    }
    decision
}

async fn wait_for_child(
    observer: &QuietAgent,
    outcome: Outcome,
) -> Result<(Outcome, model_worker::Followup), Outcome> {
    loop {
        let followup = wait_for_child_input(observer);
        let pause = observer
            .job
            .as_ref()
            .filter(|job| job.is_teammate())
            .and(observer.handoff.as_ref())
            .and_then(|(control, _)| control.pause_token());
        let next = if let Some(pause) = pause {
            match pause.until(followup).await {
                Some(next) => next,
                None => match settle_child_handoff(observer).await {
                    Some(true) => return Err(outcome),
                    None => return Err(Outcome::interrupted(outcome.messages)),
                    Some(false) => continue,
                },
            }
        } else {
            followup.await
        };
        let Some(followup) = next else {
            return Err(Outcome::interrupted(outcome.messages));
        };
        return if followup.input.is_empty() && !followup.monitor_ready {
            Err(outcome)
        } else {
            Ok((outcome, followup))
        };
    }
}

async fn wait_for_child_input(observer: &QuietAgent) -> Option<model_worker::Followup> {
    let pending = observer.tasks.wait_for_child_work(observer.job.as_ref());
    let monitor_ready = match observer.interrupt() {
        Some(interrupt) => interrupt.until(Box::pin(pending)).await?,
        None => pending.await,
    };
    let input = observer
        .job
        .as_ref()
        .map_or_else(Vec::new, |job| job.take_followup(!monitor_ready));
    Some(model_worker::Followup {
        input,
        monitor_ready,
    })
}
