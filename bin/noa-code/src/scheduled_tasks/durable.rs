use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use noa_code_tools::{PermissionMode, PermissionRules, ProtectedPaths};
use serde_json::{Map, Value, json};

use super::{EXPIRY, Fired, MAX_TASKS, cron::Cron, next_cron, recurring_next};
use crate::settings::{read_project_object, update_project_object};

const FILE: &str = "scheduled_tasks.json";
pub(super) const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

pub(super) struct Store {
    directory: PathBuf,
    cwd: PathBuf,
    mode: PermissionMode,
    rules: Arc<PermissionRules>,
    protected: ProtectedPaths,
    opened_at: i64,
    refresh_after: Instant,
    retry_claim_after: Instant,
    loaded: Option<Map<String, Value>>,
    pub jobs: BTreeMap<String, Entry>,
    pub error: Option<String>,
}

pub(super) struct Entry {
    pub cron: Cron,
    pub prompt: String,
    pub next: Option<i64>,
    pub recurring: bool,
    expires: i64,
}

impl Entry {
    fn from_record(task: &Value, id: &str, opened_at: i64) -> Option<Self> {
        if id.len() != 8 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let cron = Cron::parse(task["cron"].as_str()?).ok()?;
        let prompt = task["prompt"].as_str()?.to_owned();
        let created = task["createdAt"].as_i64()?.div_euclid(1000);
        let recurring = task["recurring"].as_bool().unwrap_or(true);
        let max_age = task["maxAgeMs"].as_i64().map_or(EXPIRY, |ms| ms / 1000);
        let expires = created.saturating_add(max_age);
        let last = task["lastFiredAt"].as_i64().map(|ms| ms / 1000);
        let scheduled_next = task["nextFireAt"].as_i64().map(|ms| ms / 1000);
        let next = if task["enabled"] == false || recurring && expires <= opened_at {
            None
        } else if recurring {
            scheduled_next
                .filter(|next| *next >= opened_at && last.is_none_or(|last| *next > last))
                .or_else(|| {
                    next_cron(
                        &cron,
                        id,
                        opened_at.max(created).max(last.unwrap_or(0)),
                        true,
                    )
                })
        } else if last.is_some() {
            None
        } else {
            scheduled_next
                .or_else(|| next_cron(&cron, id, created, false))
                .filter(|next| *next >= opened_at)
        };
        Some(Self {
            cron,
            prompt,
            next,
            recurring,
            expires,
        })
    }
}

impl Store {
    pub fn new(
        root: &Path,
        cwd: PathBuf,
        mode: PermissionMode,
        rules: Arc<PermissionRules>,
        protected: ProtectedPaths,
        now: i64,
    ) -> Self {
        Self {
            directory: root.join(".claude"),
            cwd,
            mode,
            rules,
            protected,
            opened_at: now,
            refresh_after: Instant::now(),
            retry_claim_after: Instant::now(),
            loaded: None,
            jobs: BTreeMap::new(),
            error: None,
        }
    }

    pub fn writable(&self) -> bool {
        let path = self.directory.join(FILE);
        self.rules.permits_context_file(&path)
            && self.rules.permits_scheduled_task_update(
                &self.cwd,
                &path,
                self.mode,
                &self.protected,
            )
    }

    pub fn refresh(&mut self, force: bool) {
        if !force && Instant::now() < self.refresh_after {
            return;
        }
        self.refresh_after = Instant::now() + REFRESH_INTERVAL;
        let loaded = if self.rules.permits_context_file(&self.directory.join(FILE)) {
            read_project_object(&self.directory, FILE).and_then(|object| {
                if self.loaded.as_ref() == Some(&object) {
                    return Ok(None);
                }
                let jobs = records(&object)?
                    .iter()
                    .filter_map(|task| {
                        let id = task["id"].as_str()?;
                        Some((id.to_owned(), Entry::from_record(task, id, self.opened_at)?))
                    })
                    .collect();
                Ok(Some((object, jobs)))
            })
        } else {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        };
        match loaded {
            Ok(Some((object, jobs))) => {
                self.loaded = Some(object);
                self.jobs = jobs;
                self.error = None;
            }
            Ok(None) => self.error = None,
            Err(error) => {
                self.loaded = None;
                self.jobs.clear();
                self.error = Some(error.to_string());
            }
        }
    }

    pub fn next(&self) -> Option<(&str, i64)> {
        if self.jobs.is_empty() || Instant::now() < self.retry_claim_after || !self.writable() {
            return None;
        }
        self.jobs
            .iter()
            .filter_map(|(id, job)| Some((id.as_str(), job.next?)))
            .min_by_key(|(_, next)| *next)
    }

    pub fn insert(&mut self, task: Value, session_count: usize) -> io::Result<()> {
        self.update(|tasks| {
            if tasks.len() + session_count >= MAX_TASKS {
                return Err(io::Error::other(
                    "The session already has 50 scheduled tasks.",
                ));
            }
            if tasks.iter().any(|existing| existing["id"] == task["id"]) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Scheduled task ID already exists.",
                ));
            }
            tasks.push(task);
            Ok(())
        })
    }

    pub fn delete(&mut self, id: &str) -> io::Result<bool> {
        self.update(|tasks| {
            let before = tasks.len();
            tasks.retain(|task| task["id"] != id);
            Ok(before != tasks.len())
        })
    }

    pub fn claim(&mut self, id: &str, now: i64) -> Option<Fired> {
        let opened_at = self.opened_at;
        let claimed = self.update(|tasks| {
            let Some(index) = tasks.iter().position(|task| task["id"] == id) else {
                return Ok(None);
            };
            let task = &mut tasks[index];
            let Some(job) = Entry::from_record(task, id, opened_at) else {
                return Ok(None);
            };
            let Some(due) = job.next.filter(|&next| next <= now) else {
                return Ok(None);
            };
            if job.recurring
                && now < job.expires
                && let Some(next) = recurring_next(&job.cron, id, due, now)
            {
                task["lastFiredAt"] = json!(now * 1000);
                task["nextFireAt"] = json!(next * 1000);
            } else {
                tasks.remove(index);
            }
            Ok(Some(Fired::cron(job.prompt, &job.cron, job.recurring)))
        });
        match claimed {
            Ok(fired) => fired,
            Err(error) => {
                self.retry_claim_after = Instant::now() + REFRESH_INTERVAL;
                let message = error.to_string();
                if error.kind() != io::ErrorKind::WouldBlock
                    && self.error.as_deref() != Some(&message)
                {
                    eprintln!("Cannot claim project scheduled task {id}: {error}");
                }
                self.error = Some(message);
                None
            }
        }
    }

    fn update<T>(
        &mut self,
        update: impl FnOnce(&mut Vec<Value>) -> io::Result<T>,
    ) -> io::Result<T> {
        if !self.writable() {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let result = update_project_object(&self.directory, FILE, |object| {
            records(object)?;
            let tasks = object
                .entry("tasks")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .expect("validated project scheduled tasks");
            update(tasks)
        });
        if result.is_ok() {
            self.refresh(true);
        }
        result
    }
}

fn records(object: &Map<String, Value>) -> io::Result<&[Value]> {
    match object.get("tasks") {
        Some(Value::Array(tasks)) => Ok(tasks),
        None => Ok(&[]),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid project scheduled task list.",
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::Barrier;

    use super::*;

    const OPENED: i64 = 1_700_000_000;
    const DUE: i64 = OPENED + 60;
    const ID: &str = "84e6d3c0";

    struct Workspace(PathBuf);

    impl Workspace {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(crate::managed_sessions::random_session_id().unwrap());
            fs::create_dir(&root).unwrap();
            Self(root.canonicalize().unwrap())
        }

        fn store(&self, opened_at: i64) -> Store {
            Store::new(
                &self.0,
                self.0.clone(),
                PermissionMode::WorkspaceWrite,
                Arc::default(),
                ProtectedPaths::default(),
                opened_at,
            )
        }
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn task(recurring: bool) -> Value {
        json!({
            "id":ID, "cron":"* * * * *", "prompt":"Check the report.",
            "recurring":recurring, "createdAt":OPENED * 1000, "nextFireAt":DUE * 1000,
        })
    }

    #[test]
    fn project_one_shot_is_claimed_by_at_most_one_session() {
        let workspace = Workspace::new();
        workspace.store(OPENED).insert(task(false), 0).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let results = std::thread::scope(|scope| {
            let workers = [workspace.store(OPENED), workspace.store(OPENED)].map(|mut store| {
                let barrier = barrier.clone();
                scope.spawn(move || {
                    store.refresh(true);
                    barrier.wait();
                    assert_eq!(store.next(), Some((ID, DUE)));
                    store.claim(ID, DUE)
                })
            });
            workers.map(|worker| worker.join().unwrap())
        });
        let delivered: Vec<_> = results
            .into_iter()
            .flatten()
            .map(|fired| fired.prompt)
            .collect();
        assert_eq!(delivered, ["Check the report."]);
        let mut reopened = workspace.store(OPENED);
        reopened.refresh(true);
        assert!(reopened.jobs.is_empty());
    }

    #[test]
    fn recurring_claim_is_saved_before_another_session_can_fire_it() {
        let workspace = Workspace::new();
        let mut first = workspace.store(OPENED);
        first.insert(task(true), 0).unwrap();
        let fired = first.claim(ID, DUE).unwrap();
        assert_eq!(fired.prompt, "Check the report.");
        assert_eq!(fired.cadence, "Cron * * * * *");
        let mut reopened = workspace.store(DUE);
        reopened.refresh(true);
        assert!(reopened.jobs[ID].next.unwrap() > DUE);
        assert!(reopened.claim(ID, DUE).is_none());
        assert!(reopened.delete(ID).unwrap());
        first.refresh(true);
        assert!(first.jobs.is_empty());
    }

    #[test]
    fn directory_and_file_symlinks_are_rejected_without_touching_the_destination() {
        let workspace = Workspace::new();
        let outside = Workspace::new();
        let target = outside.0.join(FILE);
        fs::write(&target, "{ \"tasks\": [] }").unwrap();
        let directory = workspace.0.join(".claude");
        symlink(&outside.0, &directory).unwrap();
        let mut store = workspace.store(OPENED);
        store.refresh(true);
        assert!(store.error.is_some());
        assert!(store.insert(task(false), 0).is_err());
        fs::remove_file(&directory).unwrap();
        fs::create_dir(&directory).unwrap();
        symlink(&target, directory.join(FILE)).unwrap();
        store.refresh(true);
        assert!(store.error.is_some());
        assert!(store.insert(task(false), 0).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "{ \"tasks\": [] }");
    }

    #[test]
    fn legacy_disabled_and_missed_jobs_are_not_dispatched_after_startup() {
        let workspace = Workspace::new();
        let mut store = workspace.store(OPENED);
        let mut disabled = task(true);
        disabled["id"] = json!("227dd21e");
        disabled["enabled"] = json!(false);
        let mut missed = task(false);
        missed.as_object_mut().unwrap().remove("nextFireAt");
        store.insert(disabled, 0).unwrap();
        store.insert(missed, 0).unwrap();
        let mut reopened = workspace.store(DUE + 120);
        reopened.refresh(true);
        assert_eq!(reopened.jobs.len(), 2);
        assert_eq!(reopened.next(), None);
        assert!(reopened.claim(ID, DUE + 121).is_none());
        assert!(reopened.claim("227dd21e", DUE + 121).is_none());
    }

    #[test]
    fn a_read_denial_prevents_updating_the_task_file() {
        let workspace = Workspace::new();
        let mut store = workspace.store(OPENED);
        let settings = json!({"permissions":{"deny":["Read(./.claude/scheduled_tasks.json)"]}});
        Arc::get_mut(&mut store.rules)
            .unwrap()
            .add_settings(
                &workspace.0,
                &workspace.0,
                true,
                settings.as_object().unwrap(),
            )
            .unwrap();
        assert_eq!(
            store.insert(task(false), 0).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied,
        );
        assert!(!store.directory.exists());
    }
}
