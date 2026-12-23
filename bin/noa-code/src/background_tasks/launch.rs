use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use noa_code_agent::{BUDGET_LIMIT_REACHED, Delegation};
use noa_code_core::ToolOutput;
use noa_code_tools::with_approval_result;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::mail::TeamMail;
use super::team_inbox::Inbox;
use super::teammates::{TeamLaunch, Teammate, TeammatePlan};
use super::{Event, Job, MailState, Mailbox, Spawn, Tasks};
use crate::{team_panes, tui};

impl Tasks {
    pub fn launch(&self, spec: Spawn, work: impl FnOnce(Job) -> Delegation) -> ToolOutput {
        self.launch_agent(spec, None, work)
    }

    pub(super) fn launch_agent(
        &self,
        spec: Spawn,
        mut team_mode: Option<TeamLaunch<'_>>,
        work: impl FnOnce(Job) -> Delegation,
    ) -> ToolOutput {
        let id = spec.id.clone();
        let teammate = team_mode.is_some();
        let revival = team_mode.as_ref().and_then(|launch| launch.revival);
        let receiving = team_mode
            .as_ref()
            .is_some_and(|launch| launch.carried.is_some());
        let mut carried_pane = team_mode
            .as_mut()
            .and_then(|launch| launch.carried.as_mut())
            .and_then(|carried| carried.pane.take());
        let inbox = if teammate {
            match self.teammate_inbox(&spec, &id) {
                Ok(inbox) => inbox,
                Err(error) => return error,
            }
        } else {
            None
        };
        let mailbox = carried_mail_state(&mut team_mode);
        let job = Job::agent(
            &spec,
            Mailbox {
                state: Mutex::new(mailbox),
                finished: Notify::new(),
                received: Notify::new(),
                inbox,
            },
            team_mode.map(launched_teammate),
            true,
        );
        loop {
            let mut data = self.0.data.lock().expect("background tasks");
            if self.spend().exhausted() {
                return ToolOutput::error(BUDGET_LIMIT_REACHED);
            }
            if data.running.contains_key(&id) || data.foreground_agents.contains_key(&id) {
                return ToolOutput::error("This subagent is already running.");
            }
            if revival.is_some() && data.teammates.get(job.teammate_name()) != Some(&id) {
                return ToolOutput::error("This teammate no longer belongs to the current team.");
            }
            let sender = match revival.and_then(|message| message.sender_id) {
                Some(sender_id) => match data.running.get(sender_id) {
                    Some(sender) if sender.is_teammate() && !sender.interrupt.requested() => {
                        Some(sender.teammate_name().to_owned())
                    }
                    _ => return ToolOutput::error("The sending teammate is no longer active."),
                },
                None => None,
            };
            if teammate
                && (job.name.as_deref() == Some("team-lead")
                    || data
                        .running
                        .values()
                        .any(|active| active.is_teammate() && active.name == job.name))
            {
                return ToolOutput::error(
                    "Choose a teammate name distinct from the team lead and active teammates.",
                );
            }
            if job.ancestors.iter().any(|ancestor| {
                data.running
                    .get(ancestor)
                    .is_some_and(|parent| parent.interrupt.requested())
            }) {
                return ToolOutput::error("The spawning subagent was interrupted.");
            }
            if let Err(error) = data.check_subagent_limit(spec.limit, teammate) {
                return error;
            }
            let mut started = job.background_start(spec.depth);
            if teammate {
                started["teammate"] = json!(true);
                started["name"] = json!(job.name);
                let pane = if let Some(pane) = carried_pane.take() {
                    self.claim_teammate_pane(&job, pane).map(Some)
                } else if revival.is_none() && !receiving {
                    self.open_teammate_pane(&job)
                } else {
                    Ok(None)
                };
                match pane {
                    Ok(pane) => {
                        if let Some(pane) = &pane {
                            record_pane(&mut started, pane);
                        }
                        *job.teammate
                            .as_ref()
                            .expect("teammate")
                            .pane
                            .lock()
                            .expect("teammate pane") = pane;
                    }
                    Err(error) => {
                        if let Some(setup) = team_panes::SetupNeeded::from_error(&error) {
                            drop(data);
                            match tui::permission_notifications::teammate_setup(setup) {
                                Ok(Some(team_panes::SetupDecision::Retry)) => continue,
                                Ok(Some(team_panes::SetupDecision::InProcess)) => {
                                    let mut team = self.0.team.lock().expect("team session");
                                    if let Some((mode, _)) = &mut team.display {
                                        *mode = team_panes::Mode::InProcess;
                                    }
                                    continue;
                                }
                                Ok(None) => (),
                                Err(error) => {
                                    return ToolOutput::error(format!(
                                        "Cannot read teammate terminal setup: {error}"
                                    ));
                                }
                            }
                        }
                        return ToolOutput::error(format!("Cannot open teammate pane: {error}"));
                    }
                }
                if let Err(error) = self.write_team_members(data.running.values().chain([&job])) {
                    return ToolOutput::error(format!("Cannot record the new teammate: {error}"));
                }
                if let Some(message) = revival {
                    let mut state = job.mailbox.state.lock().expect("subagent mailbox");
                    let MailState::Accepting { messages, .. } = &mut *state else {
                        unreachable!("new teammate mailbox");
                    };
                    let output = job.queue_message(messages, message.text, sender.as_deref());
                    if output.is_error {
                        if let Err(error) = self.write_team_members(data.running.values()) {
                            eprintln!("Cannot restore the team roster: {error}");
                        }
                        return output;
                    }
                }
                data.teammates
                    .insert(job.teammate_name().into(), id.clone());
            }
            data.finished.retain(|previous| previous.id != id);
            data.running.insert(id.clone(), job.clone());
            self.publish_subagent_activity(&data);
            data.events.push(Event::Started(started));
            break;
        }
        self.0.changed.notify_waiters();
        let future = work(job.clone());
        let output = if teammate {
            teammate_started(&job, &id, revival.is_some())
        } else {
            ToolOutput::ok(format!(
                "Background subagent started.\nAgent ID: {id}\nA completion notification will arrive when it finishes."
            ))
        };
        self.start_worker(job, future, spec.transcript);
        output
    }

    fn teammate_inbox(&self, spec: &Spawn, id: &str) -> Result<Option<Inbox>, ToolOutput> {
        let team = self.0.team.lock().expect("team session");
        match &team.storage {
            Some(storage) => Ok(Some(
                storage.teammate_inbox(spec.name.as_deref().expect("named teammate"), id),
            )),
            None if team.root.is_some() => Err(ToolOutput::error(
                "Cannot start a teammate because the team session storage is unavailable.",
            )),
            None => Ok(None),
        }
    }

    pub(super) fn start_worker(
        &self,
        job: Job,
        future: impl Future<Output = ToolOutput> + Send + 'static,
        transcript: Option<PathBuf>,
    ) {
        let approvals = self.clone();
        let approval_job = job.clone();
        let worker = tokio::spawn(crate::web_tools::with_search_limit(
            crate::web_tools::active_search_limit(),
            with_approval_result(
                move |request| approvals.request(&approval_job, request),
                future,
            ),
        ));
        let tasks = self.clone();
        tokio::spawn(async move {
            let result = match worker.await {
                Ok(output) => output,
                Err(error) => ToolOutput::error(format!("Background task failed: {error}")),
            };
            tasks.finish(job, result, transcript);
        });
    }
}

fn carried_mail_state(team_mode: &mut Option<TeamLaunch<'_>>) -> MailState {
    team_mode
        .as_mut()
        .and_then(|team| team.carried.as_mut())
        .map_or_else(MailState::open, |state| {
            let TeamMail {
                messages,
                prompts,
                shutdown_request,
            } = std::mem::take(&mut state.mail);
            MailState::Accepting {
                messages,
                prompts,
                shutdown_request,
            }
        })
}

fn launched_teammate(
    TeamLaunch {
        mode,
        profile,
        carried,
        ..
    }: TeamLaunch<'_>,
) -> Arc<Teammate> {
    let (plan, idle) = carried.map_or_else(
        || {
            (
                TeammatePlan {
                    mode,
                    ..TeammatePlan::default()
                },
                false,
            )
        },
        |state| (state.plan, state.idle),
    );
    Arc::new(Teammate {
        plan: Mutex::new(plan),
        idle: AtomicBool::new(idle),
        profile,
        ..Teammate::default()
    })
}

fn record_pane(started: &mut Value, pane: &team_panes::Pane) {
    if let Some(id) = pane.tmux_id() {
        started["tmux_pane_id"] = json!(id);
    }
    if let Some(id) = pane.iterm_id() {
        started["iterm2_session_id"] = json!(id);
    }
    if let Some(session) = pane.attach_session() {
        started["tmux_session"] = json!(session);
    }
}

fn teammate_started(job: &Job, id: &str, revived: bool) -> ToolOutput {
    let attach = job
        .teammate
        .as_ref()
        .expect("teammate")
        .pane
        .lock()
        .expect("teammate pane")
        .as_ref()
        .and_then(|pane| pane.attach_session())
        .map_or_else(String::new, |session| {
            format!("\nView teammates: tmux attach-session -t {session}")
        });
    let state = if revived {
        "resumed and received the message"
    } else {
        "started"
    };
    ToolOutput::ok(format!(
        "Teammate {} {state}.\nAgent ID: {id}\nUse SendMessage to assign work and TaskStop to stop the teammate.{attach}",
        job.label
    ))
}
