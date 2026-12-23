use std::collections::{BTreeMap, VecDeque};
use std::ffi::{OsStr, c_int, c_long, c_uint, c_void};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

use clap::Parser;

use crate::runtime::input_ready;

// https://github.com/torvalds/linux/blob/master/include/uapi/asm-generic/unistd.h
// https://github.com/torvalds/linux/blob/master/arch/x86/entry/syscalls/syscall_64.tbl
const PIDFD_OPEN: c_long = 434;
const PIDFD_SEND_SIGNAL: c_long = 424;
// https://man7.org/linux/man-pages/man2/PR_SET_CHILD_SUBREAPER.2const.html
const SET_CHILD_SUBREAPER: c_int = 36;
const SIGKILL: c_int = 9;
const ESRCH: c_int = 3;

unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn prctl(option: c_int, ...) -> c_int;
}

pub(super) fn adopt_orphans() -> io::Result<()> {
    if unsafe {
        prctl(
            SET_CHILD_SUBREAPER,
            1 as c_long,
            0 as c_long,
            0 as c_long,
            0 as c_long,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Process {
    pid: u32,
    parent: u32,
    started: u64,
}

impl Process {
    fn read(pid: u32) -> Option<Self> {
        let bytes = fs::read(format!("/proc/{pid}/stat")).ok()?;
        Self::from_stat(pid, &bytes)
    }

    fn from_stat(pid: u32, bytes: &[u8]) -> Option<Self> {
        let end = bytes.iter().rposition(|byte| *byte == b')')?;
        let mut fields = std::str::from_utf8(&bytes[end + 1..])
            .ok()?
            .split_ascii_whitespace();
        if matches!(fields.next()?, "Z" | "X" | "x") {
            return None;
        }
        Some(Self {
            pid,
            parent: fields.next()?.parse().ok()?,
            started: fields.nth(22 - 5)?.parse().ok()?,
        })
    }

    fn open(self) -> io::Result<Option<OwnedFd>> {
        let fd = unsafe { syscall(PIDFD_OPEN, self.pid as c_int, 0 as c_uint) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd as c_int) };
        Ok((Self::read(self.pid) == Some(self)).then_some(fd))
    }
}

fn descendants(
    root: u32,
    processes: impl Iterator<Item = Process>,
    include: impl Fn(&Process) -> bool,
) -> Vec<Process> {
    let mut families: BTreeMap<u32, Vec<Process>> = BTreeMap::new();
    for process in processes.filter(|process| process.pid != root) {
        families.entry(process.parent).or_default().push(process);
    }
    let mut queue = VecDeque::from([root]);
    let mut descendants = Vec::new();
    while let Some(pid) = queue.pop_front() {
        if let Some(mut children) = families.remove(&pid) {
            children.retain(&include);
            queue.extend(children.iter().map(|child| child.pid));
            descendants.extend(children);
        }
    }
    descendants
}

fn pid_in_procfs() -> io::Result<u32> {
    let root = std::process::id();
    if fs::read_link("/proc/self")? != Path::new(&root.to_string()) {
        return Err(io::Error::other("/proc uses a different PID namespace"));
    }
    Ok(root)
}

fn processes() -> io::Result<impl Iterator<Item = Process>> {
    Ok(fs::read_dir("/proc")?.filter_map(|entry| {
        let pid = entry.ok()?.file_name().to_str()?.parse().ok()?;
        Process::read(pid)
    }))
}

pub(super) fn terminate_descendants() -> io::Result<Vec<OwnedFd>> {
    let root = pid_in_procfs()?;
    let mut signalled = Vec::new();
    for process in descendants(root, processes()?, |_| true).into_iter().rev() {
        match signal_process(process) {
            Ok(Some(fd)) => signalled.push(fd),
            Ok(None) => {}
            Err(error) if error.raw_os_error() == Some(ESRCH) => {}
            Err(error) => eprintln!("noa-code: cannot stop descendant {}: {error}", process.pid),
        }
    }
    Ok(signalled)
}

fn signal_process(process: Process) -> io::Result<Option<OwnedFd>> {
    let Some(fd) = process.open()? else {
        return Ok(None);
    };
    kill(&fd)?;
    Ok(Some(fd))
}

fn kill(fd: &OwnedFd) -> io::Result<()> {
    let result = unsafe {
        syscall(
            PIDFD_SEND_SIGNAL,
            fd.as_raw_fd(),
            SIGKILL,
            std::ptr::null::<c_void>(),
            0 as c_uint,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) struct BackgroundWorker {
    pid: u32,
    process: OwnedFd,
}

fn worker_arguments(args: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut args = args.split(|&byte| byte == 0).skip(1);
    if args.next()? != b"background-worker" {
        return None;
    }
    Some((args.next()?, args.next()?))
}

fn holds_run_lock(pid: u32, lock: &Path) -> io::Result<bool> {
    let lock = lock.metadata()?;
    let owner = pid.to_string();
    for entry in fs::read_dir(format!("/proc/{pid}/fd"))? {
        let entry = entry?;
        if !entry
            .path()
            .metadata()
            .is_ok_and(|fd| (lock.dev(), lock.ino()) == (fd.dev(), fd.ino()))
        {
            continue;
        }
        let info = Path::new(&format!("/proc/{pid}/fdinfo")).join(entry.file_name());
        if fs::read_to_string(info).is_ok_and(|info| {
            info.lines().any(|line| {
                let Some(fields) = line.strip_prefix("lock:") else {
                    return false;
                };
                fields.split_ascii_whitespace().skip(1).take(4).eq([
                    "FLOCK",
                    "ADVISORY",
                    "WRITE",
                    owner.as_str(),
                ])
            })
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn terminate_background_supervisor(
    pid: u32,
    generation: &str,
    lease: &Path,
) -> io::Result<()> {
    let verified = || -> io::Result<OwnedFd> {
        pid_in_procfs()?;
        let process = Process::read(pid)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "The process has exited."))?
            .open()?
            .ok_or_else(|| io::Error::other("The process identity changed."))?;
        let executable = fs::metadata(format!("/proc/{pid}/exe"))?;
        let running = fs::metadata("/proc/self/exe")?;
        let args = fs::read(format!("/proc/{pid}/cmdline"))?;
        let args = args
            .strip_suffix(&[0])
            .unwrap_or(&args)
            .split(|byte| *byte == 0)
            .map(OsStr::from_bytes);
        let supervisor = match crate::Cli::try_parse_from(args)
            .ok()
            .and_then(|cli| cli.command)
        {
            Some(crate::Command::BackgroundSupervisor { generation: id, .. }) => id == generation,
            Some(crate::Command::Daemon(arguments)) => arguments.can_run_foreground(),
            _ => false,
        };
        if (executable.dev(), executable.ino()) != (running.dev(), running.ino())
            || !supervisor
            || !holds_run_lock(pid, lease)?
            || input_ready(&process, Duration::ZERO)?
        {
            return Err(io::Error::other(
                "The executable, invocation, or lease did not match.",
            ));
        }
        Ok(process)
    };
    let process = verified().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("Process {pid} could not be verified as the supervisor and was not signalled. {error}"),
        )
    })?;
    if let Err(error) = kill(&process)
        && error.raw_os_error() != Some(ESRCH)
    {
        return Err(error);
    }
    if !input_ready(&process, Duration::from_secs(2))? {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("Supervisor {pid} is still running after SIGKILL."),
        ));
    }
    Ok(())
}

impl BackgroundWorker {
    pub(crate) fn identify(pid: u32, id: &str, generation: &str, lock: &Path) -> io::Result<Self> {
        pid_in_procfs()?;
        let process = Process::read(pid)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "The background worker exited.")
            })?
            .open()?
            .ok_or_else(|| io::Error::other("The background worker changed."))?;
        let executable = fs::metadata(format!("/proc/{pid}/exe"))?;
        let running = fs::metadata("/proc/self/exe")?;
        let args = fs::read(format!("/proc/{pid}/cmdline"))?;
        if (executable.dev(), executable.ino()) != (running.dev(), running.ino())
            || worker_arguments(&args) != Some((id.as_bytes(), generation.as_bytes()))
            || !holds_run_lock(pid, lock)?
            || input_ready(&process, Duration::ZERO)?
        {
            return Err(io::Error::other(
                "The process does not match this background worker.",
            ));
        }
        Ok(Self { pid, process })
    }

    pub(crate) fn terminate(&self) -> io::Result<()> {
        if input_ready(&self.process, Duration::ZERO)? {
            return Ok(());
        }
        let mut children = Vec::new();
        let children_in_run = descendants(self.pid, processes()?, |child| {
            !fs::read(format!("/proc/{}/cmdline", child.pid))
                .is_ok_and(|args| worker_arguments(&args).is_some())
        });
        for child in children_in_run.into_iter().rev() {
            match child.open() {
                Ok(Some(fd)) => children.push(fd),
                Ok(None) => (),
                Err(error) if error.raw_os_error() == Some(ESRCH) => (),
                Err(error) => return Err(error),
            }
        }
        if input_ready(&self.process, Duration::ZERO)? {
            return Ok(());
        }
        for fd in children.iter().chain([&self.process]) {
            if let Err(error) = kill(fd)
                && error.raw_os_error() != Some(ESRCH)
            {
                return Err(error);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        for fd in children.iter().chain([&self.process]) {
            while !input_ready(fd, deadline.saturating_duration_since(Instant::now()))? {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "The background processes did not exit in time.",
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_process_identity_even_when_its_name_contains_closing_parentheses() {
        let stat = b"412 (node (worker) A) S 222 412 412 0 -1 256 0 0 0 0 0 0 0 0 20 0 1 0 12345 0";
        let process = Process::from_stat(412, stat).unwrap();
        assert_eq!(
            process,
            Process {
                pid: 412,
                parent: 222,
                started: 12345
            }
        );
    }

    #[test]
    fn already_exited_processes_are_excluded_from_later_shutdown_passes() {
        let stat = b"412 (node) Z 222 412 412 0 -1 256 0 0 0 0 0 0 0 0 20 0 1 0 12345 0";
        assert_eq!(Process::from_stat(412, stat), None);
    }

    #[test]
    fn enumerates_nested_descendants_without_including_its_own_sibling() {
        let process = |pid, parent| Process {
            pid,
            parent,
            started: 1,
        };
        let parent = process(2, 1);
        let sibling = process(3, 1);
        let first = process(4, 2);
        let sibling_child = process(5, 3);
        let grandchild = process(6, 4);
        let great_grandchild = process(7, 6);
        let processes = [
            great_grandchild,
            sibling_child,
            parent,
            grandchild,
            sibling,
            first,
        ];
        assert_eq!(
            descendants(2, processes.into_iter(), |_| true),
            [first, grandchild, great_grandchild]
        );
        assert_eq!(
            descendants(2, processes.into_iter(), |process| process.pid
                != grandchild.pid),
            [first]
        );
    }
}
