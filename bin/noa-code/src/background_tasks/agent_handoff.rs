use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use noa_code_agent::Interrupt;
use noa_code_tools::SkillOrigin;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::{CarriedTeammate, Job};

pub(crate) struct Carried {
    pub(crate) id: String,
    pub(crate) ancestors: Vec<String>,
    pub(crate) description: String,
    pub(crate) kind: String,
    pub(crate) skill: Option<SkillOrigin>,
    pub(crate) teammate: Option<CarriedTeammate>,
}

impl Carried {
    pub(crate) fn from_record(record: &Value) -> io::Result<Self> {
        let field = |name: &str| {
            record[name]
                .as_str()
                .ok_or_else(|| io::Error::other(format!("Missing carried subagent {name}")))
        };
        let id =
            crate::managed_sessions::parse_session_id(field("id")?).map_err(io::Error::other)?;
        let ancestors = decode_ancestry(record)?;
        let skill = if record["skill"].is_null() {
            None
        } else {
            let bytes: Vec<u8> = serde_json::from_value(record["skill"]["path"].clone())?;
            let path = PathBuf::from(OsString::from_vec(bytes));
            let name: Option<String> = serde_json::from_value(record["skill"]["name"].clone())?;
            Some(match name {
                Some(name) => SkillOrigin::Manifest { path, name },
                None => SkillOrigin::File(path),
            })
        };
        Ok(Self {
            id,
            ancestors,
            description: field("description")?.to_owned(),
            kind: field("type")?.to_owned(),
            skill,
            teammate: record
                .get("teammate")
                .filter(|value| !value.is_null())
                .map(CarriedTeammate::from_record)
                .transpose()?,
        })
    }

    fn root(&self) -> &str {
        self.ancestors.first().unwrap_or(&self.id)
    }
}

pub(crate) fn decode_ancestry(record: &Value) -> io::Result<Vec<String>> {
    let ancestors: Vec<String> = record
        .get("ancestors")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    if ancestors.iter().any(|ancestor| {
        crate::managed_sessions::parse_session_id(ancestor).as_ref() != Ok(ancestor)
    }) {
        return Err(io::Error::other("Invalid carried task ancestry"));
    }
    Ok(ancestors)
}

pub(crate) fn arrivals(agents: Vec<Carried>) -> Vec<(Carried, Arrival)> {
    let mut counts = BTreeMap::<&str, usize>::new();
    for agent in &agents {
        *counts.entry(agent.root()).or_default() += 1;
    }
    let groups: BTreeMap<_, _> = counts
        .into_iter()
        .map(|(root, count)| {
            (
                root.to_owned(),
                Arc::new(Group {
                    remaining: Mutex::new(Some(count)),
                    changed: Notify::new(),
                }),
            )
        })
        .collect();
    agents
        .into_iter()
        .map(|agent| {
            let arrival = Arrival {
                group: groups[agent.root()].clone(),
            };
            (agent, arrival)
        })
        .collect()
}

struct Group {
    remaining: Mutex<Option<usize>>,
    changed: Notify,
}

pub(crate) struct Arrival {
    group: Arc<Group>,
}

impl Arrival {
    pub(crate) async fn wait(self) -> bool {
        {
            let mut remaining = self.group.remaining.lock().expect("carried subagent group");
            let Some(count) = remaining.as_mut() else {
                return false;
            };
            *count -= 1;
            if *count == 0 {
                self.group.changed.notify_waiters();
            }
        }
        loop {
            let changed = self.group.changed.notified();
            match *self.group.remaining.lock().expect("carried subagent group") {
                Some(0) => return true,
                None => return false,
                Some(_) => {}
            }
            changed.await;
        }
    }
}

impl Drop for Arrival {
    fn drop(&mut self) {
        let mut remaining = self.group.remaining.lock().expect("carried subagent group");
        if remaining.is_some_and(|count| count > 0) {
            *remaining = None;
            self.group.changed.notify_waiters();
        }
    }
}

#[derive(Default)]
pub(crate) struct Control {
    state: Mutex<State>,
    changed: Notify,
}

#[derive(Default)]
struct State {
    phase: Phase,
    pause: Interrupt,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Disabled,
    Running,
    Requested,
    Paused,
    Transferred,
    Finished,
}

impl Control {
    pub(crate) fn enable(&self) {
        self.state.lock().expect("subagent transfer").phase = Phase::Running;
    }

    pub(crate) fn pause_token(&self) -> Option<Interrupt> {
        let state = self.state.lock().expect("subagent transfer");
        matches!(state.phase, Phase::Running | Phase::Requested).then(|| state.pause.clone())
    }

    pub(crate) fn available(&self) -> bool {
        self.state.lock().expect("subagent transfer").phase == Phase::Running
    }

    pub(crate) fn requested(&self) -> bool {
        self.state.lock().expect("subagent transfer").phase == Phase::Requested
    }

    pub(crate) fn moving(&self) -> bool {
        matches!(
            self.state.lock().expect("subagent transfer").phase,
            Phase::Requested | Phase::Paused
        )
    }

    pub(crate) fn transferred(&self) -> bool {
        self.state.lock().expect("subagent transfer").phase == Phase::Transferred
    }

    pub(crate) fn offer(self: &Arc<Self>, job: Job) -> Option<Offer> {
        let mut state = self.state.lock().expect("subagent transfer");
        if state.phase != Phase::Running {
            return None;
        }
        state.phase = Phase::Requested;
        state.pause.request();
        Some(Offer {
            control: self.clone(),
            job,
        })
    }

    pub(crate) async fn settle(&self, ready: bool) -> bool {
        {
            let mut state = self.state.lock().expect("subagent transfer");
            if state.phase != Phase::Requested {
                return false;
            }
            if !ready {
                state.phase = Phase::Running;
                state.pause = Interrupt::default();
                self.changed.notify_waiters();
                return false;
            }
            state.phase = Phase::Paused;
        }
        self.changed.notify_waiters();
        loop {
            let changed = self.changed.notified();
            match self.state.lock().expect("subagent transfer").phase {
                Phase::Paused => {}
                phase => return phase == Phase::Transferred,
            }
            changed.await;
        }
    }

    pub(crate) fn finish(&self) {
        self.state.lock().expect("subagent transfer").phase = Phase::Finished;
        self.changed.notify_waiters();
    }
}

pub(crate) struct Offer {
    control: Arc<Control>,
    job: Job,
}

impl Offer {
    pub(crate) fn id(&self) -> &str {
        &self.job.id
    }

    pub(crate) fn record(&self) -> Value {
        let skill = self.job.skill.as_ref().map(|skill| match skill {
            SkillOrigin::File(path) => json!({"path":path.as_os_str().as_bytes()}),
            SkillOrigin::Manifest { path, name } => {
                json!({"path":path.as_os_str().as_bytes(),"name":name})
            }
        });
        json!({"id":self.job.id,"ancestors":self.job.ancestors,"description":self.job.description,"type":self.job.agent_type,"skill":skill,"teammate":self.job.carried_teammate().map(|state| state.record())})
    }

    pub(crate) async fn ready(&self) -> bool {
        loop {
            let changed = self.control.changed.notified();
            match self.control.state.lock().expect("subagent transfer").phase {
                Phase::Requested => {}
                phase => return phase == Phase::Paused,
            }
            changed.await;
        }
    }

    pub(crate) fn commit(self) {
        self.control.state.lock().expect("subagent transfer").phase = Phase::Transferred;
        self.control.changed.notify_waiters();
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        let mut state = self.control.state.lock().expect("subagent transfer");
        if matches!(state.phase, Phase::Requested | Phase::Paused) {
            state.phase = Phase::Running;
            state.pause = Interrupt::default();
            self.control.changed.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_restore_failure_releases_only_its_own_group_without_admitting_it() {
        let agent = |id: &str, ancestors| Carried {
            id: id.to_owned(),
            ancestors,
            description: String::new(),
            kind: String::new(),
            skill: None,
            teammate: None,
        };
        let mut pending = arrivals(vec![
            agent("parent", Vec::new()),
            agent("child", vec!["parent".into()]),
            agent("other", Vec::new()),
        ])
        .into_iter();
        let (_, parent) = pending.next().unwrap();
        let (_, child) = pending.next().unwrap();
        let (_, other) = pending.next().unwrap();
        let mut waiting = std::pin::pin!(child.wait());
        assert!(
            std::future::poll_fn(|cx| {
                std::task::Poll::Ready(std::future::Future::poll(waiting.as_mut(), cx))
            })
            .await
            .is_pending()
        );
        assert!(other.wait().await);
        drop(parent);
        assert!(!waiting.await);
    }
}
