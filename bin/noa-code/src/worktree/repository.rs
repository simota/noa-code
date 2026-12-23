use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::SUBAGENT_LOCK;
use super::change_request::ChangeRequest;
use super::command::{git, success};
use super::inventory::{directory, registered, registration, revision, worktree_list};
use super::temporary::Temporary;
use crate::managed_sessions::random_session_id;

pub struct Repository {
    pub checkout: PathBuf,
    pub(super) main: PathBuf,
    pub(super) registered: Vec<PathBuf>,
}

impl Repository {
    pub fn main_checkout(&self) -> Option<&Path> {
        self.main
            .join(".git")
            .exists()
            .then_some(self.main.as_path())
    }

    pub fn same_repository(&self, other: &Self) -> bool {
        self.main == other.main
    }

    pub(crate) fn has_linked_worktrees(&self) -> bool {
        self.registered.len() > 1
    }

    pub(crate) fn contains_directory(&self, path: &Path) -> bool {
        let checkout = noa_code_tools::project_root(path);
        self.registered
            .iter()
            .any(|registered| registered == checkout)
    }

    pub(crate) fn nested_worktree_branches(&self) -> io::Result<Vec<(PathBuf, Option<String>)>> {
        let records = worktree_list(&self.checkout)?;
        Ok(self
            .registered
            .iter()
            .filter(|path| {
                *path != &self.checkout && path.starts_with(&self.checkout) && path.is_dir()
            })
            .map(|path| {
                let branch = registration(&records, path).and_then(|mut rows| {
                    rows.find_map(|row| {
                        let branch = row.strip_prefix(b"branch refs/heads/")?;
                        std::str::from_utf8(branch).ok().map(str::to_owned)
                    })
                });
                (path.clone(), branch)
            })
            .collect())
    }

    pub fn open(cwd: &Path) -> io::Result<Self> {
        let checkout = success(git(cwd).args(["rev-parse", "--show-toplevel"]).output()?)?;
        let checkout = Path::new(OsStr::from_bytes(
            checkout.strip_suffix(b"\n").unwrap_or(&checkout),
        ))
        .canonicalize()?;
        let registered = registered(cwd)?;
        if !cwd.starts_with(&checkout) || !registered.contains(&checkout) {
            return Err(io::Error::other(
                "the launch directory is outside its registered Git checkout",
            ));
        }
        let main = registered
            .first()
            .ok_or_else(|| io::Error::other("no Git worktrees"))?
            .canonicalize()?;
        Ok(Self {
            checkout,
            main,
            registered,
        })
    }

    pub async fn enter(
        &self,
        name: Option<&str>,
        use_head: bool,
        existing_only: bool,
        include_allowed: impl Fn(&Path, &Path, &Path) -> bool,
    ) -> io::Result<PathBuf> {
        let request = name.map(ChangeRequest::parse).transpose()?.flatten();
        let name = match (request.as_ref(), name) {
            (Some(request), _) => format!("pr-{}", request.number),
            (_, Some(name)) => worktree_name(name)?,
            (_, None) if existing_only => {
                return Err(io::Error::other("specify a worktree name when resuming"));
            }
            (_, None) => format!("session-{}", random_session_id()?),
        };
        let destination = self.destination(&name)?;
        if directory(&destination)? {
            if self.registered.contains(&destination) && self.checkout_for(&destination)? {
                return Ok(destination);
            }
            return Err(io::Error::other(format!(
                "{} is not a registered worktree of this repository",
                destination.display(),
            )));
        }
        if existing_only {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("worktree {} does not exist", destination.display()),
            ));
        }
        if let Some(request) = request {
            let fetched = request.fetch(&self.checkout).await.map_err(|error| {
                io::Error::other(format!(
                    "Failed to fetch PR/MR #{} from origin: {error}",
                    request.number
                ))
            })?;
            let base = revision(&self.checkout, &fetched.reference)?
                .ok_or_else(|| io::Error::other("fetched PR/MR head is not a commit"))?;
            self.create_at(&name, &destination, &base, None, include_allowed)?;
        } else {
            let base = self.base_commit(use_head).await?;
            self.create_at(&name, &destination, &base, None, include_allowed)?;
        }
        Ok(destination)
    }

    pub fn temporary(
        &self,
        base: &str,
        include_allowed: impl Fn(&Path, &Path, &Path) -> bool,
    ) -> io::Result<Temporary> {
        let id = random_session_id()?;
        let name = format!("agent-{id}");
        let path = self.destination(&name)?;
        if directory(&path)? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "temporary worktree path already exists",
            ));
        }
        let lock = format!("{SUBAGENT_LOCK}{} {id}", std::process::id());
        let reference = self.create_at(&name, &path, base, Some(&lock), include_allowed)?;
        Ok(Temporary {
            path,
            main: self.main.clone(),
            reference,
            base: base.to_owned(),
            lock,
        })
    }

    pub(crate) fn destination(&self, name: &str) -> io::Result<PathBuf> {
        for parent in [
            self.main.join(".claude"),
            self.main.join(".claude/worktrees"),
        ] {
            directory(&parent)?;
        }
        Ok(self.main.join(".claude/worktrees").join(name))
    }
}

pub(super) fn worktree_name(name: &str) -> io::Result<String> {
    if name.split('/').any(|part| {
        !part
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            || !part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-+".contains(&byte))
    }) {
        return Err(io::Error::other("invalid worktree name"));
    }
    Ok(name.replace('/', "+"))
}
