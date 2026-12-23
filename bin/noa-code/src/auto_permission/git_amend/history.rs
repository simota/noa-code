use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::DirBuilder;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use crate::settings::{private_directory, read_object, replace_object};

use super::valid_oid;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Repository {
    Identity(String),
    Path(PathBuf),
}

impl Repository {
    pub(super) fn record(&self) -> Value {
        match self {
            Self::Identity(identity) => json!({"identity":identity}),
            Self::Path(path) => json!({"path":path.as_os_str().as_bytes()}),
        }
    }

    pub(super) fn from_record(record: &Value) -> io::Result<Self> {
        if let Some(identity) = record["identity"].as_str() {
            return Ok(Self::Identity(identity.to_owned()));
        }
        let bytes: Vec<u8> = serde_json::from_value(record["path"].clone())?;
        Ok(Self::Path(PathBuf::from(OsString::from_vec(bytes))))
    }
}

type ByRepository = BTreeMap<Repository, BTreeSet<String>>;

#[derive(Default)]
pub(crate) struct CommitHistory {
    pub(super) created: ByRepository,
    pub(super) pushed: ByRepository,
}

#[derive(Clone, Default)]
pub(crate) struct SessionCommits(Arc<Mutex<SessionHistory>>);

#[derive(Default)]
struct SessionHistory {
    evidence: CommitHistory,
    storage: Option<Storage>,
    dirty: bool,
}

#[derive(PartialEq, Eq)]
struct Storage {
    directory: PathBuf,
    file: String,
    writable: bool,
}

impl SessionCommits {
    pub(crate) fn attach(
        &mut self,
        state: &Path,
        transcript: &str,
        writable: bool,
    ) -> io::Result<()> {
        let storage = Storage {
            directory: state.join("git-history"),
            file: format!("{transcript}.json"),
            writable,
        };
        {
            let mut history = self.0.lock().expect("session commits");
            if history.storage.as_ref() == Some(&storage) {
                return history.flush();
            }
            if history.storage.is_none() {
                let mut saved = storage.load()?;
                history.dirty = saved.merge(std::mem::take(&mut history.evidence));
                history.evidence = saved;
                history.storage = Some(storage);
                return history.flush();
            }
        }
        let evidence = storage.load()?;
        *self = Self(Arc::new(Mutex::new(SessionHistory {
            evidence,
            storage: Some(storage),
            dirty: false,
        })));
        Ok(())
    }

    pub(crate) fn record(&self, confirmed: CommitHistory) -> io::Result<()> {
        let mut history = self.0.lock().expect("session commits");
        let changed = history.evidence.merge(confirmed);
        history.dirty |= changed;
        history.flush()
    }

    pub(super) fn created(&self, repository: &Repository, head: &str) -> bool {
        self.0
            .lock()
            .expect("session commits")
            .evidence
            .created
            .get(repository)
            .is_some_and(|commits| commits.contains(head))
    }

    pub(super) fn pushed(&self, repository: &Repository) -> BTreeSet<String> {
        self.0
            .lock()
            .expect("session commits")
            .evidence
            .pushed
            .get(repository)
            .cloned()
            .unwrap_or_default()
    }
}

impl SessionHistory {
    fn flush(&mut self) -> io::Result<()> {
        if self.dirty
            && let Some(storage) = &self.storage
            && storage.writable
        {
            storage.save(&self.evidence)?;
            self.dirty = false;
        }
        Ok(())
    }
}

impl CommitHistory {
    pub(crate) fn record(&self) -> Value {
        let encode = |history: &ByRepository| {
            history
                .iter()
                .map(|(repo, oids)| json!([repo.record(), oids]))
                .collect::<Vec<_>>()
        };
        json!({"created":encode(&self.created),"pushed":encode(&self.pushed)})
    }

    pub(crate) fn from_record(record: &Value) -> io::Result<Self> {
        let decode = |name: &str| -> io::Result<ByRepository> {
            let rows: Vec<(Value, BTreeSet<String>)> =
                serde_json::from_value(record[name].clone())?;
            rows.into_iter()
                .map(|(repo, oids)| {
                    if oids.iter().any(|oid| !valid_oid(oid)) {
                        return Err(io::Error::other("Invalid Git object ID in Bash result"));
                    }
                    Ok((Repository::from_record(&repo)?, oids))
                })
                .collect()
        };
        Ok(Self {
            created: decode("created")?,
            pushed: decode("pushed")?,
        })
    }

    fn merge(&mut self, other: Self) -> bool {
        let created = merge_oids(&mut self.created, other.created);
        let pushed = merge_oids(&mut self.pushed, other.pushed);
        created || pushed
    }
}

fn merge_oids(target: &mut ByRepository, other: ByRepository) -> bool {
    let mut changed = false;
    for (repository, oids) in other {
        let existing = target.entry(repository).or_default();
        let before = existing.len();
        existing.extend(oids);
        changed |= existing.len() != before;
    }
    changed
}

impl Storage {
    fn load(&self) -> io::Result<CommitHistory> {
        let Some(dir) = private_directory(&self.directory)? else {
            return Ok(CommitHistory::default());
        };
        let mut record = read_object(&dir.join(&self.file), &dir)?;
        Ok(CommitHistory {
            created: decode_oids(record.remove("created"))?,
            pushed: decode_oids(record.remove("pushed"))?,
        })
    }

    fn save(&self, history: &CommitHistory) -> io::Result<()> {
        let created = encode_oids(&history.created);
        let pushed = encode_oids(&history.pushed);
        if created.is_empty() && pushed.is_empty() {
            return Ok(());
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.directory)?;
        let directory = private_directory(&self.directory)?
            .ok_or_else(|| io::Error::other("Git history directory must be private"))?;
        let record = Map::from_iter([
            ("created".into(), Value::Object(created)),
            ("pushed".into(), Value::Object(pushed)),
        ]);
        replace_object(&directory.join(&self.file), &record)?;
        std::fs::File::open(directory)?.sync_all()
    }
}

fn encode_oids(repositories: &ByRepository) -> Map<String, Value> {
    repositories
        .iter()
        .filter_map(|(repo, oids)| match repo {
            Repository::Identity(identity) => Some((identity.clone(), json!(oids))),
            Repository::Path(_) => None,
        })
        .collect()
}

fn decode_oids(value: Option<Value>) -> io::Result<ByRepository> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    let repositories: BTreeMap<String, BTreeSet<String>> = serde_json::from_value(value)?;
    repositories
        .into_iter()
        .map(|(identity, oids)| {
            if oids.iter().all(|oid| valid_oid(oid)) {
                Ok((Repository::Identity(identity), oids))
            } else {
                Err(io::Error::other("invalid object ID in saved Git history"))
            }
        })
        .collect()
}
