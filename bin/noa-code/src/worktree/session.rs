use super::*;
use noa_code_core::file_lock::{FileLock, LockError};

pub(crate) struct SessionCheckout {
    pub(crate) path: PathBuf,
    pub(crate) branch: Option<String>,
    pub(crate) origin: PathBuf,
    pub(crate) main: PathBuf,
    backing: Backing,
}

enum Backing {
    Git {
        identity: String,
        owner: Option<Owner>,
        _usage: Option<FileLock>,
    },
    Hook {
        launch: Box<hooks::Launch>,
        git_identity: Option<String>,
        _usage: FileLock,
    },
}

pub(crate) struct Removal<'a> {
    checkout: &'a SessionCheckout,
    _directory: Option<FileLock>,
    discard: bool,
}

struct Owner {
    base: String,
    reference: String,
    lock: String,
}

#[derive(Default)]
pub(crate) struct RemovedChanges {
    pub(crate) files: usize,
    pub(crate) commits: usize,
    pub(crate) kept_branch: bool,
    pub(crate) kept_worktree: bool,
}

impl SessionCheckout {
    pub(crate) async fn named(
        repository: &Repository,
        name: Option<&str>,
        use_head: bool,
        include_allowed: impl Fn(&Path, &Path, &Path) -> bool,
    ) -> io::Result<(Self, bool)> {
        let name = name
            .map(session_worktree_name)
            .unwrap_or_else(|| random_session_id().map(|id| format!("session-{id}")))?;
        let path = repository.destination(&name)?;
        require_utf8(&path)?;
        let existing = directory(&path)?;
        let base = repository.base_commit(use_head).await?;
        let reference = format!("refs/heads/worktree-{name}");
        let lock = format!(
            "noa-code MCP session {} {}",
            std::process::id(),
            random_session_id()?
        );
        let original_identity = if existing {
            if !repository.checkout_for(&path)?
                || branch(&path)?.as_deref() != reference.strip_prefix("refs/heads/")
            {
                return Err(io::Error::other(
                    "the named path is not the expected Git worktree",
                ));
            }
            let original = checkout_identity(&path)?;
            lock_worktree(&repository.main, &path, &lock)?;
            Some(original)
        } else {
            repository.create_at(&name, &path, &base, Some(&lock), include_allowed)?;
            None
        };
        let result = Self::from_path(repository, path.clone()).and_then(|mut checkout| {
            if original_identity
                .is_some_and(|identity| checkout_identity(&path).ok() != Some(identity))
            {
                return Err(io::Error::other("the worktree changed while locking it"));
            }
            if let Backing::Git { owner, .. } = &mut checkout.backing {
                *owner = Some(Owner {
                    base,
                    reference,
                    lock: lock.clone(),
                });
            }
            Ok((checkout, existing))
        });
        if result.is_err() {
            let _ = unlock_owned(&repository.main, &path, &lock);
        }
        result
    }

    pub(crate) async fn hooked(
        origin: &Path,
        name: Option<&str>,
        directories: crate::settings::DirectorySettings,
        rules: &noa_code_tools::PermissionRules,
    ) -> Result<Self, String> {
        if let Some(name) = name {
            session_worktree_name(name).map_err(|error| error.to_string())?;
        }
        let launch = hooks::Launch::create(origin, name, directories, rules).await?;
        let checkout = (|| {
            let path = launch.root().to_owned();
            require_utf8(&path)?;
            rules.change_directory_target(origin, &path)?;
            let git_identity = hook_git_identity(&path)?;
            let main = Repository::open(origin)
                .map_or_else(|_| origin.to_owned(), |repository| repository.main);
            let usage = lock_directory(&path)?;
            launch.verify()?;
            Ok::<_, io::Error>(Self {
                path,
                branch: None,
                origin: origin.to_owned(),
                main,
                backing: Backing::Hook {
                    launch: Box::new(launch),
                    git_identity,
                    _usage: usage,
                },
            })
        })();
        checkout.map_err(|error| error.to_string())
    }

    pub(crate) fn existing(
        launch: &Path,
        current: &Path,
        path: PathBuf,
        previous: Option<&Self>,
    ) -> io::Result<Self> {
        require_utf8(&path)?;
        let candidate = Repository::open(&path)?;
        let current_repo = Repository::open(current);
        if !current_repo
            .as_ref()
            .is_ok_and(|repo| repo.same_repository(&candidate))
            && (previous.is_some() || !candidate.main.starts_with(launch))
        {
            return Err(io::Error::other("the path is outside this Git workspace"));
        }
        if path == current {
            return Err(io::Error::other("already in this worktree"));
        }
        let managed = verify_location(&path)?;
        if previous.is_some() && managed.as_ref() != Some(&path) {
            return Err(io::Error::other(
                "switching worktrees requires a registered path under .claude/worktrees",
            ));
        }
        let mut checkout = Self::from_path(&candidate, path)?;
        checkout.origin = if let Some(previous) = previous {
            previous.origin.clone()
        } else {
            current_repo
                .ok()
                .filter(|repository| repository.same_repository(&candidate))
                .map_or(candidate.main, |repository| repository.checkout)
        };
        let usage = FileLock::try_shared(fs::File::open(&checkout.path)?)?;
        checkout.verify()?;
        if let Backing::Git { _usage: slot, .. } = &mut checkout.backing {
            *slot = Some(usage);
        }
        Ok(checkout)
    }

    fn from_path(repository: &Repository, path: PathBuf) -> io::Result<Self> {
        if !repository.checkout_for(&path)? {
            return Err(io::Error::other(
                "the path must be the root of a linked Git worktree",
            ));
        }
        Ok(Self {
            branch: branch(&path)?,
            backing: Backing::Git {
                identity: checkout_identity(&path)?,
                owner: None,
                _usage: None,
            },
            path,
            origin: repository.checkout.clone(),
            main: repository.main.clone(),
        })
    }

    pub(crate) fn verify(&self) -> io::Result<()> {
        let bound = match &self.backing {
            Backing::Git { identity, .. } => {
                self.path.canonicalize().as_deref().ok() == Some(self.path.as_path())
                    && checkout_identity(&self.path).as_ref().ok() == Some(identity)
            }
            Backing::Hook {
                launch,
                git_identity,
                ..
            } => {
                launch.verify()?;
                hook_git_identity(&self.path).as_ref().ok() == Some(git_identity)
            }
        };
        if !bound {
            return Err(io::Error::other(
                "the worktree is missing or has been replaced",
            ));
        }
        Ok(())
    }

    fn owned(&self) -> io::Result<&Owner> {
        let Backing::Git {
            owner: Some(owner), ..
        } = &self.backing
        else {
            return Err(io::Error::other(
                "This session does not own this worktree. Use action: \"keep\" to leave it.",
            ));
        };
        self.verify()?;
        let records = worktree_list(&self.main)?;
        let expected = format!("locked {}", owner.lock);
        if !registration(&records, &self.path)
            .is_some_and(|mut fields| fields.any(|field| field == expected.as_bytes()))
        {
            return Err(io::Error::other(
                "The session no longer holds the worktree lock.",
            ));
        }
        Ok(owner)
    }

    pub(crate) fn prepare_removal(&self, discard: bool) -> io::Result<Removal<'_>> {
        let directory = match &self.backing {
            Backing::Git { .. } => {
                self.owned()?;
                Some(lock_directory(&self.path)?)
            }
            Backing::Hook { .. } => {
                if !discard {
                    return Err(io::Error::other(
                        "A hook created this worktree. Use discard_changes: true to remove it or action: \"keep\" to preserve it.",
                    ));
                }
                None
            }
        };
        self.verify()?;
        Ok(Removal {
            checkout: self,
            _directory: directory,
            discard,
        })
    }

    fn removal_changes(&self) -> io::Result<RemovedChanges> {
        let owner = self.owned()?;
        let mut command = git(&self.path);
        neutralize_checkout_filters(&self.path, &mut command)?;
        let status = success(
            command
                .args([
                    "-c",
                    "core.ignoreStat=false",
                    "-c",
                    "core.filemode=true",
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--no-renames",
                    "--ignored=matching",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ])
                .output()?,
        )?;
        let mut command = git(&self.path);
        command.args(["rev-list", "--count", "HEAD"]);
        if revision(&self.path, &owner.reference)?.is_some() {
            command.arg(&owner.reference);
        }
        let commits = success(command.arg("--not").arg(&owner.base).output()?)?;
        let commits = std::str::from_utf8(&commits)
            .map_err(io::Error::other)?
            .trim()
            .parse()
            .map_err(io::Error::other)?;
        Ok(RemovedChanges {
            files: status
                .split(|byte| *byte == 0)
                .filter(|row| !row.is_empty())
                .count(),
            commits,
            ..RemovedChanges::default()
        })
    }
}

impl Removal<'_> {
    pub(crate) async fn remove(self) -> io::Result<RemovedChanges> {
        if let Backing::Hook { launch, .. } = &self.checkout.backing {
            self.checkout.verify()?;
            let removed = launch.remove(true).await.is_ok()
                && matches!(self.checkout.path.symlink_metadata(), Err(error) if error.kind() == io::ErrorKind::NotFound);
            return Ok(RemovedChanges {
                kept_worktree: !removed,
                ..RemovedChanges::default()
            });
        }
        self.remove_git()
    }

    fn remove_git(self) -> io::Result<RemovedChanges> {
        let checkout = self.checkout;
        let discard = self.discard;
        let mut changes = checkout.removal_changes()?;
        if !discard && (changes.files != 0 || changes.commits != 0) {
            return Err(io::Error::other(format!(
                "Worktree has {} uncommitted file(s) and {} unmerged commit(s). Use discard_changes: true to remove them or action: \"keep\" to preserve them.",
                changes.files, changes.commits
            )));
        }
        if !discard {
            let tracked = success(
                git(&checkout.path)
                    .args(["ls-files", "-v", "-z"])
                    .output()?,
            )?;
            if tracked.split(|byte| *byte == 0).any(|row| {
                row.first()
                    .is_some_and(|flag| *flag == b'S' || flag.is_ascii_lowercase())
            }) {
                return Err(io::Error::other(
                    "Worktree has index flags that can hide local changes. Use discard_changes: true to remove it or action: \"keep\" to preserve it.",
                ));
            }
        }
        let owner = checkout.owned()?;
        let branch_tip = revision(&checkout.path, &owner.reference)?;
        let mut command = git(&checkout.main);
        neutralize_checkout_filters(&checkout.path, &mut command)?;
        command.args(["worktree", "remove"]);
        if discard {
            command.arg("--force");
        }
        unlock_owned(&checkout.main, &checkout.path, &owner.lock)?;
        let result = command
            .arg("--")
            .arg(&checkout.path)
            .output()
            .and_then(success);
        if let Err(error) = result {
            if checkout.verify().is_ok() {
                lock_worktree(&checkout.main, &checkout.path, &owner.lock)?;
            }
            return Err(error);
        }
        if let Some(tip) = branch_tip {
            let entry = format!("branch {}", owner.reference);
            changes.kept_branch = !worktree_list(&checkout.main).is_ok_and(|records| {
                !records
                    .split(|byte| *byte == 0)
                    .any(|row| row == entry.as_bytes())
                    && git(&checkout.main)
                        .args(["update-ref", "-d", &owner.reference, &tip])
                        .output()
                        .is_ok_and(|result| result.status.success())
            });
        }
        Ok(changes)
    }
}

impl Drop for SessionCheckout {
    fn drop(&mut self) {
        if let Backing::Git {
            owner: Some(owner), ..
        } = &self.backing
        {
            let _ = unlock_owned(&self.main, &self.path, &owner.lock);
        }
    }
}

fn session_worktree_name(name: &str) -> io::Result<String> {
    if name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"./_-".contains(&byte))
    {
        return Err(io::Error::other("invalid worktree name"));
    }
    worktree_name(name)
}

fn lock_directory(path: &Path) -> io::Result<FileLock> {
    FileLock::try_exclusive(fs::File::open(path)?).map_err(|error| match error {
        LockError::Held(_) => io::Error::other("Another session is using this worktree."),
        LockError::Failed(error) => error,
    })
}

fn hook_git_identity(path: &Path) -> io::Result<Option<String>> {
    let result = git(path).args(["rev-parse", "--show-toplevel"]).output()?;
    if !result.status.success() {
        match path.join(".git").symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
            Ok(_) => {}
        }
    }
    let root = success(result)?;
    let root = Path::new(OsStr::from_bytes(root.strip_suffix(b"\n").unwrap_or(&root)));
    if root.canonicalize()? != path {
        return Err(io::Error::other(
            "WorktreeCreate returned a directory where Git resolves to a different working tree",
        ));
    }
    Ok(Some(checkout_identity(path)?))
}

fn lock_worktree(main: &Path, path: &Path, lock: &str) -> io::Result<()> {
    success(
        git(main)
            .args(["worktree", "lock", "--reason", lock, "--"])
            .arg(path)
            .output()?,
    )?;
    Ok(())
}

fn require_utf8(path: &Path) -> io::Result<()> {
    if path.to_str().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "MCP worktree paths must be valid UTF-8",
        ));
    }
    Ok(())
}

fn branch(path: &Path) -> io::Result<Option<String>> {
    let result = git(path)
        .args(["symbolic-ref", "--quiet", "HEAD"])
        .output()?;
    if result.status.code() == Some(1) {
        return Ok(None);
    }
    let name = String::from_utf8(success(result)?).map_err(io::Error::other)?;
    let name = name.trim_end_matches('\n');
    Ok(Some(
        name.strip_prefix("refs/heads/").unwrap_or(name).to_owned(),
    ))
}
