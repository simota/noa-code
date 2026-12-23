use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use noa_code_core::file_lock::FileLock;
use serde_json::{Map, Value, json};

use super::{Job, team_inbox::Inbox};
use crate::managed_sessions;
use crate::settings::{lock_personal_file, read_project_object, update_project_object};

const CONFIG: &str = "config.json";
const OWNER: &str = ".noa-code-session.json";

pub(super) struct TeamStorage {
    session: String,
    config: PathBuf,
    tasks: PathBuf,
    lead_inbox: Inbox,
    _lock: FileLock,
}

impl TeamStorage {
    pub(super) fn open(root: &Path, session: &str) -> io::Result<Self> {
        let session = managed_sessions::parse_session_id(session).map_err(io::Error::other)?;
        let name = format!("session-{}", &session[..8]);
        DirBuilder::new().recursive(true).mode(0o700).create(root)?;
        let root = root.canonicalize()?;
        let tasks = directory(&directory(&root.join("tasks"))?.join(&name))?;
        let lock = lock_personal_file(&tasks.join(".noa-code-team.lock"))?;
        let teams = directory(&root.join("teams"))?;
        let config = teams.join(&name);
        let owner = read_project_object(&tasks, OWNER)?;
        let previous = read_project_object(&config, CONFIG)?;
        if owner.get("sessionId").is_some_and(|id| id != &session)
            || !previous.is_empty()
                && (owner.is_empty()
                    || previous.get("leadSessionId").and_then(Value::as_str) != Some(&session))
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "team name is already used by another session",
            ));
        }
        update_project_object(&tasks, OWNER, |object| {
            object.insert("sessionId".into(), json!(session));
            Ok(())
        })?;
        let team = Self {
            lead_inbox: Inbox::new(&config, "team-lead", &session),
            session,
            config,
            tasks,
            _lock: lock,
        };
        team.write_members(std::iter::empty())?;
        Ok(team)
    }

    pub(super) fn session_id(&self) -> &str {
        &self.session
    }

    pub(super) fn task_directory(&self) -> &Path {
        &self.tasks
    }

    pub(super) fn config_directory(&self) -> &Path {
        &self.config
    }

    pub(super) fn teammate_inbox(&self, name: &str, agent_id: &str) -> Inbox {
        Inbox::new(&self.config, name, agent_id)
    }

    pub(super) fn lead_inbox(&self) -> Inbox {
        self.lead_inbox.clone()
    }

    pub(super) fn write_members<'a>(&self, jobs: impl Iterator<Item = &'a Job>) -> io::Result<()> {
        let mut members = vec![json!({
            "name": "team-lead",
            "agentId": self.session,
            "sessionId": self.session,
            "agentType": "team-lead",
        })];
        members.extend(jobs.filter_map(|job| {
            let teammate = job.teammate.as_ref()?;
            let mut member = Map::from_iter([
                ("name".into(), json!(job.teammate_name())),
                ("agentId".into(), json!(job.id)),
                ("sessionId".into(), json!(job.id)),
                (
                    "status".into(),
                    json!(if job.is_idle() { "idle" } else { "working" }),
                ),
            ]);
            if let Some(profile) = &teammate.profile {
                member.insert("agentType".into(), json!(profile));
            }
            if let Some(pane) = teammate.pane.lock().expect("teammate pane").as_ref() {
                if let Some(id) = pane.tmux_id() {
                    member.insert("tmuxPaneId".into(), json!(id));
                }
                if let Some(id) = pane.iterm_id() {
                    member.insert("iterm2SessionId".into(), json!(id));
                }
            }
            Some(Value::Object(member))
        }));
        update_project_object(&self.config, CONFIG, |config| {
            config.insert(
                "name".into(),
                json!(format!("session-{}", &self.session[..8])),
            );
            config.insert("leadAgentId".into(), json!(self.session));
            config.insert("leadSessionId".into(), json!(self.session));
            config.insert("members".into(), json!(members));
            Ok(())
        })
    }

    pub(super) fn remove_config(&self) -> io::Result<()> {
        let config = read_project_object(&self.config, CONFIG)?;
        if config.get("leadSessionId").and_then(Value::as_str) == Some(&self.session) {
            fs::remove_dir_all(&self.config)?;
        }
        Ok(())
    }
}

pub(super) fn directory(path: &Path) -> io::Result<PathBuf> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    if !path.symlink_metadata()?.is_dir() || path.canonicalize()? != path {
        return Err(io::Error::other(
            "team state directory must not be a symlink",
        ));
    }
    Ok(path.to_owned())
}
