use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use noa_code_tools::WorktreeIncludes;

use super::command::{git, success};
use super::filters::neutralize_checkout_filters;
use super::inventory::directory;
use super::repository::Repository;

impl Repository {
    pub(super) fn create_at(
        &self,
        name: &str,
        destination: &Path,
        base: &str,
        lock: Option<&str>,
        include_allowed: impl Fn(&Path, &Path, &Path) -> bool,
    ) -> io::Result<String> {
        let branch = format!("worktree-{name}");
        let reference = format!("refs/heads/{branch}");
        success(
            git(&self.checkout)
                .args(["check-ref-format", &reference])
                .output()?,
        )?;
        let config = Path::new(".worktreeinclude");
        let includes =
            if include_allowed(config, &self.main.join(config), &destination.join(config)) {
                self.include_files(base)?
            } else {
                Vec::new()
            };
        let mut command = git(&self.checkout);
        neutralize_checkout_filters(&self.checkout, &mut command)?;
        for parent in [
            self.main.join(".claude"),
            self.main.join(".claude/worktrees"),
        ] {
            if !directory(&parent)? {
                match fs::create_dir(&parent) {
                    Ok(()) => {}
                    Err(error)
                        if error.kind() == io::ErrorKind::AlreadyExists && directory(&parent)? => {}
                    Err(error) => return Err(error),
                }
            }
        }
        command.args(["worktree", "add", "--no-track", "-b", &branch]);
        if let Some(lock) = lock {
            command.args(["--lock", "--reason", lock]);
        }
        success(command.arg("--").arg(destination).arg(base).output()?)?;
        for path in includes {
            if include_allowed(&path, &self.main.join(&path), &destination.join(&path))
                && let Err(error) = WorktreeIncludes::copy_file(&self.main, destination, &path)
            {
                eprintln!(
                    "could not copy worktree include {}: {error}",
                    path.display()
                );
            }
        }
        Ok(reference)
    }

    fn include_files(&self, base: &str) -> io::Result<Vec<PathBuf>> {
        let Some(includes) = WorktreeIncludes::read(&self.main)? else {
            return Ok(Vec::new());
        };
        let result = success(
            git(&self.main)
                .args([
                    "ls-files",
                    "--others",
                    "--ignored",
                    "--exclude-standard",
                    "-z",
                    "--",
                    ".",
                    ":(exclude,top).claude/worktrees",
                ])
                .output()?,
        )?;
        let mut candidates: Vec<_> = git_paths(&result)
            .filter(|path| {
                path.components().all(
                    |part| matches!(part, Component::Normal(name) if !name.eq_ignore_ascii_case(".git")),
                ) && includes.matches(path)
            })
            .collect();
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let parents = candidates
            .iter()
            .flat_map(|path| path.ancestors().skip(1))
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
        let ignored = ignored_directories(&self.main, parents)?;
        let tracked = success(
            git(&self.main)
                .args(["ls-tree", "-r", "--name-only", "-z", base])
                .output()?,
        )?;
        let tracked: BTreeSet<_> = git_paths(&tracked).collect();
        candidates.retain(|path| {
            path.ancestors()
                .skip(1)
                .filter(|parent| ignored.contains(parent))
                .last()
                .is_none_or(|parent| includes.enters_directory(parent))
                && !path.ancestors().any(|parent| tracked.contains(parent))
                && !tracked
                    .range(*path..)
                    .next()
                    .is_some_and(|entry| entry.starts_with(path))
        });
        Ok(candidates.into_iter().map(Path::to_path_buf).collect())
    }

    pub(super) fn checkout_for(&self, path: &Path) -> io::Result<bool> {
        let checkout = Self::open(path)?;
        Ok(checkout.main == self.main
            && checkout.checkout == path
            && checkout.checkout != checkout.main)
    }
}

fn git_paths(output: &[u8]) -> impl Iterator<Item = &Path> {
    output
        .split(|byte| *byte == 0)
        .filter(|value| !value.is_empty())
        .map(|value| Path::new(OsStr::from_bytes(value)))
}

fn ignored_directories<'a>(
    cwd: &Path,
    parents: BTreeSet<&'a Path>,
) -> io::Result<BTreeSet<&'a Path>> {
    if parents.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut process = git(cwd)
        .args(["check-ignore", "--stdin", "-z"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = process.stdin.take().expect("piped Git stdin");
    let (output, written) = std::thread::scope(|scope| {
        let input_paths = &parents;
        let writer = scope.spawn(move || {
            for path in input_paths {
                input.write_all(path.as_os_str().as_bytes())?;
                input.write_all(b"/\0")?;
            }
            Ok::<_, io::Error>(())
        });
        let output = process.wait_with_output();
        (output, writer.join().expect("Git directory input writer"))
    });
    let output = output?;
    if output.status.code() == Some(1) && output.stderr.is_empty() {
        written?;
        return Ok(BTreeSet::new());
    }
    let output = success(output)?;
    written?;
    Ok(git_paths(&output)
        .filter_map(|path| parents.get(path).copied())
        .collect())
}
