use std::collections::{BTreeMap, BTreeSet};
use std::io;

use serde_json::{Value, json};

use super::{Data, Job, Kind, MailState, Notification, NotificationKind, Tasks, agent_handoff};
use crate::managed_sessions;
use crate::shell_mode::process as shell_process;

pub(crate) struct Handoff {
    pub(crate) shells: Vec<shell_process::Offer>,
    pub(crate) agents: Vec<agent_handoff::Offer>,
    pub(crate) schedules: Vec<Value>,
    pub(crate) team: Option<TeamOffer>,
}

pub(crate) struct TeamOffer {
    pub(super) source: Tasks,
    pub(super) session: String,
}

impl TeamOffer {
    pub(crate) fn record(&self) -> Value {
        let data = self.source.0.data.lock().expect("background tasks");
        let notices = data.notifications.iter().filter(|notice| notice.child_shell.is_none()).map(|notice| {
            json!({"text":notice.text,"wake_model":notice.wake_model,"plan":notice.kind == NotificationKind::TeamPlan,"receipt":notice.receipt})
        }).collect::<Vec<_>>();
        json!({"session":self.session,"notices":notices,"members":data.teammates})
    }
}

impl Drop for TeamOffer {
    fn drop(&mut self) {
        self.source.0.team.lock().expect("team session").offering = false;
    }
}

pub(crate) struct CarriedTeam {
    pub(crate) session: String,
    pub(super) notices: Vec<Notification>,
    pub(super) members: BTreeMap<String, String>,
}

impl CarriedTeam {
    pub(crate) fn from_record(record: &Value) -> std::io::Result<Self> {
        let session = record["session"]
            .as_str()
            .ok_or_else(|| std::io::Error::other("Missing carried team ID"))?;
        let session = managed_sessions::parse_session_id(session).map_err(std::io::Error::other)?;
        let members: BTreeMap<String, String> = record
            .get("members")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        let mut ids = BTreeSet::new();
        if members.iter().any(|(name, id)| {
            !noa_code_tools::valid_agent_name(name)
                || matches!(name.as_str(), "main" | "team-lead")
                || managed_sessions::parse_session_id(name).is_ok()
                || managed_sessions::parse_session_id(id).as_ref() != Ok(id)
                || !ids.insert(id)
        }) {
            return Err(io::Error::other("Invalid carried team members"));
        }
        let rows: Vec<Value> = serde_json::from_value(record["notices"].clone())?;
        let notices = rows
            .into_iter()
            .map(|mut row| {
                Ok(Notification {
                    text: serde_json::from_value(row["text"].take())?,
                    wake_model: row["wake_model"] == true,
                    kind: if row["plan"] == true {
                        NotificationKind::TeamPlan
                    } else {
                        NotificationKind::Completion
                    },
                    receipt: serde_json::from_value(row["receipt"].take())?,
                    child_shell: None,
                })
            })
            .collect::<std::io::Result<_>>()?;
        Ok(Self {
            session,
            notices,
            members,
        })
    }
}

impl Handoff {
    pub(crate) async fn ready(&self) -> bool {
        for agent in &self.agents {
            if !agent.ready().await {
                return false;
            }
        }
        true
    }
}

impl Tasks {
    pub(crate) fn handoff_stops(&self) -> Option<BTreeMap<String, String>> {
        let data = self.0.data.lock().expect("background tasks");
        Self::handoff_stops_in(&data)
    }

    fn handoff_stops_in(data: &Data) -> Option<BTreeMap<String, String>> {
        let monitor_owners: BTreeSet<_> = data
            .running
            .values()
            .filter(|job| job.kind == Kind::Monitor)
            .filter_map(|job| job.ancestors.first())
            .collect();
        let mut stops = BTreeMap::new();
        for job in data.running.values() {
            let owner = job.ancestors.first().unwrap_or(&job.id);
            if !job.pane_ready_for_handoff() {
                return None;
            }
            if matches!(job.kind, Kind::Monitor | Kind::Mcp) || monitor_owners.contains(owner) {
                stops.insert(job.id.clone(), job.label.clone());
                continue;
            }
            if !job.interrupt.requested()
                && job
                    .shell_process
                    .as_ref()
                    .is_some_and(|process| process.can_offer())
            {
                continue;
            }
            if !job.interrupt.requested()
                && job
                    .handoff
                    .as_ref()
                    .is_some_and(|handoff| handoff.available())
                && Self::agent_boundary(data, job)
            {
                continue;
            }
            return None;
        }
        Some(stops)
    }

    fn agent_boundary(data: &Data, job: &Job) -> bool {
        !data.notifications.iter().any(|notice| {
            notice
                .child_shell
                .as_ref()
                .is_some_and(|owner| owner.ancestors.last() == Some(&job.id))
        }) && job
            .mailbox
            .state
            .lock()
            .expect("subagent mailbox")
            .portable(job.is_teammate())
    }

    pub(crate) fn freeze_handoff_mailbox(&self, job: &Job) -> bool {
        let data = self.0.data.lock().expect("background tasks");
        if job.interrupt.requested()
            || !Self::agent_boundary(&data, job)
            || data.running.values().any(|child| {
                child.ancestors.contains(&job.id)
                    && (child.interrupt.requested()
                        || !child
                            .handoff
                            .as_ref()
                            .is_some_and(|control| control.moving())
                            && !child
                                .shell_process
                                .as_ref()
                                .is_some_and(|process| process.offered()))
            })
        {
            return false;
        }
        let mut mailbox = job.mailbox.state.lock().expect("subagent mailbox");
        if !mailbox.portable(job.is_teammate()) {
            return false;
        }
        let previous = std::mem::replace(&mut *mailbox, MailState::Closing);
        *mailbox = MailState::Transferring(Box::new(previous));
        true
    }

    pub(crate) fn reopen_handoff_mailbox(&self, job: &Job) {
        let mut mailbox = job.mailbox.state.lock().expect("subagent mailbox");
        let MailState::Transferring(previous) =
            std::mem::replace(&mut *mailbox, MailState::Closing)
        else {
            unreachable!("frozen handoff mailbox");
        };
        *mailbox = *previous;
        job.mailbox.received.notify_waiters();
    }

    pub(crate) fn offer_handoff(
        &self,
        approved_stops: &BTreeMap<String, String>,
    ) -> io::Result<Handoff> {
        let data = self.0.data.lock().expect("background tasks");
        let changed = || io::Error::other("The running tasks changed. Try again.");
        let stops = Self::handoff_stops_in(&data).ok_or_else(changed)?;
        if stops.keys().any(|id| !approved_stops.contains_key(id)) {
            return Err(changed());
        }
        let mut offer = Handoff {
            shells: Vec::new(),
            agents: Vec::new(),
            schedules: self.schedules().snapshot(true),
            team: None,
        };
        for job in data
            .running
            .values()
            .filter(|job| !stops.contains_key(&job.id))
        {
            if let (Some(process), Kind::Shell { respond }) = (&job.shell_process, job.kind) {
                offer
                    .shells
                    .push(process.offer(respond, &job.ancestors).ok_or_else(changed)?);
            } else if let Some(control) = &job.handoff {
                offer
                    .agents
                    .push(control.offer(job.clone()).ok_or_else(changed)?);
            }
        }
        let mut team = self.0.team.lock().expect("team session");
        if let Some(storage) = &team.storage {
            let session = storage.session_id().to_owned();
            team.offering = true;
            offer.team = Some(TeamOffer {
                source: self.clone(),
                session,
            });
        }
        Ok(offer)
    }

    pub(crate) fn release_handoff(&self, offers: Handoff) {
        let mut data = self.0.data.lock().expect("background tasks");
        let moved_agents = !offers.agents.is_empty();
        for offer in offers.shells {
            let job = data.running.remove(offer.id()).expect("offered Bash task");
            offer.commit();
            job.interrupt.request();
        }
        for offer in offers.agents {
            let job = data.running.remove(offer.id()).expect("paused subagent");
            if let Some(teammate) = &job.teammate
                && let Some(pane) = teammate.pane.lock().expect("teammate pane").take()
            {
                pane.release();
            }
            offer.commit();
        }
        if moved_agents {
            self.publish_subagent_activity(&data);
        }
        if offers.team.is_some() {
            drop(self.release_team());
        }
        drop(data);
        self.0.changed.notify_waiters();
    }

    pub(crate) fn approve_handoff(
        &self,
        confirm: impl FnOnce(&BTreeMap<String, String>) -> io::Result<bool>,
    ) -> io::Result<Option<BTreeMap<String, String>>> {
        let stops = self.handoff_stops().ok_or_else(|| {
            io::Error::other("Wait for this session's local tasks and teammates to finish.")
        })?;
        if !stops.is_empty() && !confirm(&stops)? {
            return Ok(None);
        }
        Ok(Some(stops))
    }
}
