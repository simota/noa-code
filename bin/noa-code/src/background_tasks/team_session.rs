use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::handoff::CarriedTeam;
use super::mail::external_message_text;
use super::team_inbox::Inbox;
use super::team_storage::TeamStorage;
use super::{Event, Job, Notification, NotificationKind, Tasks, team_storage};
use crate::{managed_sessions, team_panes};

pub(crate) fn pane_directory(team: &Path, id: &str) -> std::io::Result<PathBuf> {
    let panes = team_storage::directory(&team.join("panes"))?;
    let id = managed_sessions::parse_session_id(id).map_err(std::io::Error::other)?;
    let endpoint = panes.join(id);
    std::fs::DirBuilder::new().mode(0o700).create(&endpoint)?;
    Ok(endpoint)
}

pub(crate) fn write_pane_message(
    team: &Path,
    id: &str,
    name: &str,
    text: &str,
) -> std::io::Result<()> {
    Inbox::new(team, name, id).append_external("pane input", text)?;
    Ok(())
}

impl Tasks {
    pub(crate) fn configure_team(
        &self,
        root: PathBuf,
        session: impl FnOnce() -> std::io::Result<String>,
    ) -> std::io::Result<()> {
        self.0.team.lock().expect("team session").root = Some(root);
        self.rebind_team(session)
    }

    pub(crate) fn rebind_team(
        &self,
        session: impl FnOnce() -> std::io::Result<String>,
    ) -> std::io::Result<()> {
        let mut team = self.0.team.lock().expect("team session");
        let Some(root) = &team.root else {
            return Ok(());
        };
        let id = session()?;
        if team
            .storage
            .as_ref()
            .is_some_and(|storage| storage.session_id().eq_ignore_ascii_case(&id))
        {
            return Ok(());
        }
        let root = root.clone();
        self.checklist().unbind_team();
        if let Some(watcher) = team.watcher.take() {
            watcher.abort();
        }
        if let Some(previous) = team.storage.take() {
            previous.remove_config()?;
        }
        let storage = TeamStorage::open(&root, &id)?;
        if let Err(error) = self.checklist().bind_team(storage.task_directory()) {
            if let Err(cleanup) = storage.remove_config() {
                eprintln!("Cannot remove the agent team configuration: {cleanup}");
            }
            return Err(error);
        }
        let session_id = storage.session_id().to_owned();
        team.storage = Some(storage);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let state = Arc::downgrade(&self.0);
            team.watcher = Some(
                runtime
                    .spawn(async move {
                        let mut interval =
                            tokio::time::interval(std::time::Duration::from_millis(250));
                        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                        loop {
                            interval.tick().await;
                            let Some(state) = state.upgrade() else {
                                break;
                            };
                            if !Self(state).receive_team_mail(&session_id) {
                                break;
                            }
                        }
                    })
                    .abort_handle(),
            );
        }
        Ok(())
    }

    fn receive_team_mail(&self, session_id: &str) -> bool {
        let mut data = self.0.data.lock().expect("background tasks");
        let team = self.0.team.lock().expect("team session");
        let Some(storage) = team
            .storage
            .as_ref()
            .filter(|storage| storage.session_id() == session_id)
        else {
            return false;
        };
        if team.offering {
            return true;
        }
        for job in data.running.values() {
            job.receive_external_mail();
        }
        data.approvals
            .retain(|request| !request.job.interrupt.requested());
        let messages = storage.lead_inbox().take_external();
        if !messages.is_empty() {
            data.events.push(Event::TeamMail);
            data.notifications
                .extend(messages.into_iter().map(|message| Notification {
                    text: external_message_text(message),
                    wake_model: true,
                    child_shell: None,
                    kind: NotificationKind::Completion,
                    receipt: None,
                }));
            self.0.changed.notify_waiters();
        }
        true
    }

    pub(crate) fn team_session_id(&self) -> Option<String> {
        self.0
            .team
            .lock()
            .expect("team session")
            .storage
            .as_ref()
            .map(|storage| storage.session_id().into())
    }

    pub(crate) fn receive_team(&self, carried: CarriedTeam) {
        let mut data = self.0.data.lock().expect("background tasks");
        data.teammates.extend(carried.members);
        if !carried.notices.is_empty() {
            data.events.push(Event::TeamMail);
            data.notifications.extend(carried.notices);
            self.0.changed.notify_waiters();
        }
    }

    pub(crate) fn close_team(&self) {
        if let Some(storage) = self.release_team()
            && let Err(error) = storage.remove_config()
        {
            eprintln!("Cannot remove the agent team configuration: {error}");
        }
    }

    pub(super) fn release_team(&self) -> Option<TeamStorage> {
        let mut team = self.0.team.lock().expect("team session");
        self.checklist().unbind_team();
        if let Some(watcher) = team.watcher.take() {
            watcher.abort();
        }
        team.storage.take()
    }

    pub(crate) fn receives_team_mail(&self) -> bool {
        self.0.team.lock().expect("team session").watcher.is_some()
    }

    pub(crate) fn set_teammate_mode(&self, mode: team_panes::Mode, cwd: PathBuf) {
        self.0.team.lock().expect("team session").display = Some((mode, cwd));
    }

    pub(super) fn open_teammate_pane(
        &self,
        job: &Job,
    ) -> std::io::Result<Option<team_panes::Pane>> {
        let team = self.0.team.lock().expect("team session");
        let Some(storage) = &team.storage else {
            return Ok(None);
        };
        let Some((mode, cwd)) = &team.display else {
            return Ok(None);
        };
        let pane = team_panes::Pane::open(
            *mode,
            storage.config_directory(),
            storage.session_id(),
            &job.id,
            job.teammate_name(),
            cwd,
        )?;
        if let (Some(pane), Some(run)) = (&pane, self.run_directory()) {
            pane.bind_run(run)?;
        }
        Ok(pane)
    }

    pub(super) fn claim_teammate_pane(
        &self,
        job: &Job,
        pane: team_panes::CarriedPane,
    ) -> std::io::Result<team_panes::Pane> {
        let team = self.0.team.lock().expect("team session");
        let storage = team.storage.as_ref().expect("carried teammate team");
        let pane = pane.claim(
            storage.config_directory(),
            storage.session_id(),
            &job.id,
            job.teammate_name(),
        )?;
        if let Some(run) = self.run_directory() {
            pane.bind_run(run)?;
        }
        Ok(pane)
    }

    pub(super) fn write_team_members<'a>(
        &self,
        jobs: impl Iterator<Item = &'a Job>,
    ) -> std::io::Result<()> {
        if let Some(storage) = &self.0.team.lock().expect("team session").storage {
            storage.write_members(jobs)?;
        }
        Ok(())
    }

    pub(super) fn lead_inbox(&self) -> Option<Inbox> {
        self.0
            .team
            .lock()
            .expect("team session")
            .storage
            .as_ref()
            .map(TeamStorage::lead_inbox)
    }
}
