use std::collections::BTreeSet;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use tokio::process::Command;

use crate::ProtectedPaths;

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub(crate) struct WritePath {
    path: PathBuf,
    device: u64,
    inode: u64,
    directory: bool,
}

impl WritePath {
    pub(crate) fn resolve(path: &Path) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let metadata = path.metadata()?;
        if !metadata.is_dir() && !metadata.is_file() {
            return Err(io::Error::other(
                "sandbox write path must be a file or directory",
            ));
        }
        Ok(Self {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
            directory: metadata.is_dir(),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn check_metadata(&self, metadata: &std::fs::Metadata) -> io::Result<()> {
        if self.device != metadata.dev()
            || self.inode != metadata.ino()
            || self.directory != metadata.is_dir()
            || !self.directory && !metadata.is_file()
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "sandbox write path changed after authorization",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Default, serde::Deserialize, serde::Serialize)]
pub(crate) struct BashPolicy {
    pub(crate) write_paths: Vec<WritePath>,
    pub(crate) block_network_sockets: bool,
    #[serde(default)]
    pub(crate) denied: PathDenials,
}

#[derive(Clone, Default, serde::Deserialize, serde::Serialize)]
pub(crate) struct PathDenials {
    pub(crate) read: BTreeSet<PathBuf>,
    pub(crate) write: BTreeSet<PathBuf>,
    #[serde(default)]
    pub(crate) read_patterns: BTreeSet<String>,
    #[serde(default)]
    pub(crate) write_patterns: BTreeSet<String>,
}

impl PathDenials {
    pub(crate) fn is_empty(&self) -> bool {
        self.read.is_empty()
            && self.write.is_empty()
            && self.read_patterns.is_empty()
            && self.write_patterns.is_empty()
    }

    pub(crate) fn extend(&mut self, other: &Self) {
        self.read.extend(other.read.iter().cloned());
        self.write.extend(other.write.iter().cloned());
        self.read_patterns
            .extend(other.read_patterns.iter().cloned());
        self.write_patterns
            .extend(other.write_patterns.iter().cloned());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    ReadOnly,
    WorkspaceWrite,
    Full,
}

impl PermissionMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::Full => "full",
        }
    }
}

pub fn sandbox_backend() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS Seatbelt"
    } else if cfg!(all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )) {
        "Linux Landlock"
    } else {
        "Unsupported platform"
    }
}

pub fn sandbox_probe(cwd: &Path) -> io::Result<()> {
    probe(
        PermissionMode::WorkspaceWrite,
        cwd,
        &[],
        &ProtectedPaths::default(),
        &BashPolicy::default(),
    )
}

pub fn resolve_shell_binary(value: &str) -> Option<PathBuf> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    let name = path.file_name().and_then(|name| name.to_str())?;
    if !matches!(name, "bash" | "zsh") {
        return None;
    }
    let metadata = std::fs::metadata(&path).ok()?;
    (metadata.is_file() && metadata.permissions().mode() & 0o111 != 0).then_some(path)
}

pub(crate) fn probe(
    mode: PermissionMode,
    cwd: &Path,
    directories: &[PathBuf],
    protected: &ProtectedPaths,
    policy: &BashPolicy,
) -> io::Result<()> {
    let output = bash(mode, cwd, directories, protected, policy, None)?
        .into_std()
        .args(["--noprofile", "--norc", "-c", ":"])
        .current_dir(cwd)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Sandbox probe exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

pub(crate) fn bash(
    mode: PermissionMode,
    cwd: &Path,
    directories: &[PathBuf],
    protected: &ProtectedPaths,
    policy: &BashPolicy,
    shell: Option<&Path>,
) -> io::Result<Command> {
    if mode == PermissionMode::Full
        && protected.0.is_empty()
        && !policy.block_network_sockets
        && policy.denied.is_empty()
    {
        return Ok(match shell {
            Some(path) => Command::new(path),
            None => Command::new("bash"),
        });
    }
    let mut command = platform_bash(mode, cwd, directories, protected, policy, shell)?;
    command.env("LANGUAGE", "en");
    Ok(command)
}

#[cfg(target_os = "macos")]
fn platform_bash(
    mode: PermissionMode,
    cwd: &Path,
    directories: &[PathBuf],
    protected: &ProtectedPaths,
    policy: &BashPolicy,
    shell: Option<&Path>,
) -> io::Result<Command> {
    let mut profile = String::from("(version 1) (allow default)");
    if mode != PermissionMode::Full {
        profile.push_str(
            " (deny file-write*) (deny network*) (allow file-write-data (literal \"/dev/null\"))",
        );
    } else if policy.block_network_sockets {
        profile.push_str(" (deny network*)");
    }
    let mut command = Command::new("/usr/bin/sandbox-exec");
    if mode == PermissionMode::WorkspaceWrite {
        let cwd = primary_workspace(cwd, directories)?;
        for (index, directory) in workspace_directories(&cwd, directories).enumerate() {
            let key = format!("WORKSPACE_{index}");
            profile.push_str(&format!(" (allow file-write* (subpath (param \"{key}\")))"));
            let mut parameter = std::ffi::OsString::from(format!("{key}="));
            parameter.push(check_directory(directory)?);
            command.arg("-D").arg(parameter);
        }
        for (index, grant) in policy.write_paths.iter().enumerate() {
            if grant.path.canonicalize()? != grant.path {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "sandbox write path changed after authorization",
                ));
            }
            grant.check_metadata(&grant.path.symlink_metadata()?)?;
            let key = format!("EXTRA_WRITE_{index}");
            let predicate = if grant.directory {
                "subpath"
            } else {
                "literal"
            };
            profile.push_str(&format!(
                " (allow file-write* ({predicate} (param \"{key}\")))"
            ));
            let mut parameter = std::ffi::OsString::from(format!("{key}="));
            parameter.push(&grant.path);
            command.arg("-D").arg(parameter);
        }
    }
    let denied_reads = resolve_denials(&policy.denied.read)?;
    let denied_writes = resolve_denials(&policy.denied.write)?;
    for (operation, prefix, paths) in [
        ("file-read*", "DENY_READ", &denied_reads),
        ("file-write*", "DENY_WRITE", &denied_writes),
    ] {
        for (index, path) in paths.iter().enumerate() {
            add_seatbelt_denial(
                &mut profile,
                &mut command,
                operation,
                &format!("{prefix}_{index}"),
                path,
            );
        }
    }
    for (operation, patterns) in [
        ("file-read*", &policy.denied.read_patterns),
        ("file-write*", &policy.denied.write_patterns),
    ] {
        for pattern in patterns {
            profile.push_str(&format!(" (deny {operation} (regex #\"{pattern}\"))"));
        }
    }
    for (index, path) in protected.0.iter().enumerate() {
        add_seatbelt_denial(
            &mut profile,
            &mut command,
            "file-write*",
            &format!("PROTECTED_{index}"),
            path,
        );
    }
    command
        .arg("-p")
        .arg(profile)
        .arg(shell.unwrap_or_else(|| Path::new("/bin/bash")));
    Ok(command)
}

#[cfg(target_os = "macos")]
fn add_seatbelt_denial(
    profile: &mut String,
    command: &mut Command,
    operation: &str,
    key: &str,
    path: &Path,
) {
    profile.push_str(&format!(
        " (deny {operation} (literal (param \"{key}\")) (subpath (param \"{key}\")))"
    ));
    let mut parameter = std::ffi::OsString::from(format!("{key}="));
    parameter.push(path);
    command.arg("-D").arg(parameter);
}

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
pub(crate) fn resolve_denials(paths: &BTreeSet<PathBuf>) -> io::Result<BTreeSet<PathBuf>> {
    let mut resolved = paths.clone();
    for path in paths {
        for ancestor in path.ancestors() {
            match ancestor.canonicalize() {
                Ok(actual) => {
                    resolved
                        .insert(actual.join(path.strip_prefix(ancestor).expect("path ancestor")));
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
        }
    }
    Ok(resolved)
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
fn platform_bash(
    mode: PermissionMode,
    cwd: &Path,
    directories: &[PathBuf],
    protected: &ProtectedPaths,
    policy: &BashPolicy,
    shell: Option<&Path>,
) -> io::Result<Command> {
    let mode = if protected.0.is_empty() {
        mode
    } else {
        PermissionMode::ReadOnly
    };
    linux::bash(mode, cwd, directories, policy, shell)
}

#[cfg(not(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
)))]
fn platform_bash(
    _: PermissionMode,
    _: &Path,
    _: &[PathBuf],
    _: &ProtectedPaths,
    _: &BashPolicy,
    _: Option<&Path>,
) -> io::Result<Command> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no sandbox backend for this platform",
    ))
}

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
fn workspace_directories<'a>(
    cwd: &'a Path,
    directories: &'a [PathBuf],
) -> impl Iterator<Item = &'a Path> {
    std::iter::once(cwd).chain(directories.iter().map(PathBuf::as_path))
}

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
fn check_directory(directory: &Path) -> io::Result<PathBuf> {
    let canonical = directory.canonicalize()?;
    if canonical != directory || !canonical.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "working directory changed after authorization",
        ));
    }
    Ok(canonical)
}

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
fn primary_workspace(cwd: &Path, directories: &[PathBuf]) -> io::Result<PathBuf> {
    if directories.is_empty() {
        cwd.canonicalize()
    } else {
        check_directory(cwd)
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
mod linux {
    use std::ffi::{c_int, c_long};
    use std::fs::OpenOptions;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;

    use super::*;

    // Linux UAPI: include/uapi/linux/landlock.h and include/uapi/asm-generic/unistd.h.
    const CREATE_RULESET: c_long = 444;
    const ADD_RULE: c_long = 445;
    const RESTRICT_SELF: c_long = 446;
    const VERSION: u32 = 1;
    const PATH_BENEATH: u32 = 1;
    const WRITE_FILE: u64 = 1 << 1;
    const REMOVE_AND_MAKE: u64 = 0x1ff0;
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;
    const TCP_BIND_CONNECT: u64 = 3;
    const O_PATH: i32 = 0o10000000;
    const SET_NO_NEW_PRIVS: c_int = 38;

    #[repr(C)]
    struct Ruleset {
        filesystem: u64,
        network: u64,
    }

    #[repr(C, packed)]
    struct PathBeneath {
        access: u64,
        parent: i32,
    }

    unsafe extern "C" {
        fn syscall(number: c_long, ...) -> c_long;
        fn prctl(option: c_int, ...) -> c_int;
    }

    pub fn bash(
        mode: PermissionMode,
        cwd: &Path,
        directories: &[PathBuf],
        policy: &BashPolicy,
        shell: Option<&Path>,
    ) -> io::Result<Command> {
        if !policy.denied.read.is_empty()
            || mode == PermissionMode::Full && !policy.denied.write.is_empty()
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Landlock cannot enforce the requested sandbox path denials",
            ));
        }
        let denied = resolve_denials(&policy.denied.write)?;
        let abi = unsafe { syscall(CREATE_RULESET, std::ptr::null::<Ruleset>(), 0usize, VERSION) };
        if abi < 4 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Landlock ABI 4 or newer is required",
            ));
        }
        let access = WRITE_FILE | REMOVE_AND_MAKE | REFER | TRUNCATE;
        let rules = Ruleset {
            filesystem: if mode == PermissionMode::Full {
                0
            } else {
                access
            },
            network: TCP_BIND_CONNECT,
        };
        let fd = unsafe { syscall(CREATE_RULESET, &raw const rules, size_of::<Ruleset>(), 0u32) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let ruleset = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        if mode == PermissionMode::WorkspaceWrite {
            let cwd = primary_workspace(cwd, directories)?;
            for directory in workspace_directories(&cwd, directories) {
                let directory = check_directory(directory)?;
                if !write_grant(&directory, true, &denied)? {
                    continue;
                }
                let parent = open_path(&directory)?;
                let bound = std::fs::read_link(format!("/proc/self/fd/{}", parent.as_raw_fd()))?;
                if bound != directory {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "working directory changed while configuring sandbox",
                    ));
                }
                permit(&ruleset, parent.as_raw_fd(), access)?;
            }
            for grant in &policy.write_paths {
                if !write_grant(&grant.path, grant.directory, &denied)? {
                    continue;
                }
                let path = open_path(&grant.path)?;
                grant.check_metadata(&path.metadata()?)?;
                let bound = std::fs::read_link(format!("/proc/self/fd/{}", path.as_raw_fd()))?;
                if bound != grant.path {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "sandbox write path changed after authorization",
                    ));
                }
                let access = if grant.directory {
                    access
                } else {
                    WRITE_FILE | TRUNCATE
                };
                permit(&ruleset, path.as_raw_fd(), access)?;
            }
        }
        if mode != PermissionMode::Full && write_grant(Path::new("/dev/null"), false, &denied)? {
            let null = open_path(Path::new("/dev/null"))?;
            permit(&ruleset, null.as_raw_fd(), WRITE_FILE | TRUNCATE)?;
        }
        let block_network_sockets = policy.block_network_sockets;
        let mut command = Command::new(shell.unwrap_or_else(|| Path::new("/bin/bash")));
        unsafe {
            command.pre_exec(move || {
                if prctl(SET_NO_NEW_PRIVS, 1usize, 0usize, 0usize, 0usize) < 0
                    || syscall(RESTRICT_SELF, ruleset.as_raw_fd(), 0u32) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                if block_network_sockets {
                    network_filter()?;
                }
                Ok(())
            });
        }
        Ok(command)
    }

    fn write_grant(path: &Path, directory: bool, denied: &BTreeSet<PathBuf>) -> io::Result<bool> {
        if denied.iter().any(|deny| path.starts_with(deny)) {
            return Ok(false);
        }
        if directory && denied.iter().any(|deny| deny.starts_with(path)) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "Landlock cannot exclude a denied path inside the writable directory {}",
                    path.display()
                ),
            ));
        }
        Ok(true)
    }

    fn open_path(path: &Path) -> io::Result<std::fs::File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(O_PATH)
            .open(path)
    }

    fn network_filter() -> io::Result<()> {
        #[repr(C)]
        struct Instruction(u16, u8, u8, u32);

        #[repr(C)]
        struct Program {
            length: u16,
            instructions: *const Instruction,
        }

        // Linux UAPI: include/uapi/linux/{audit,filter,prctl,seccomp}.h and syscall tables.
        #[cfg(target_arch = "x86_64")]
        let (arch, socket, socket_pair) = (0xc000_003e, 41, 53);
        #[cfg(target_arch = "aarch64")]
        let (arch, socket, socket_pair) = (0xc000_00b7, 198, 199);
        let load = |offset| Instruction(0x20, 0, 0, offset);
        let equal = |value, yes, no| Instruction(0x15, yes, no, value);
        let result = |action| Instruction(0x06, 0, 0, action);
        const KILL_PROCESS: u32 = 0x8000_0000;
        const PERMISSION_DENIED: u32 = 0x0005_000d;
        const ALLOW: u32 = 0x7fff_0000;
        const IO_URING_SETUP: u32 = 425;
        const PIDFD_GETFD: u32 = 438;
        const UNIX: u32 = 1;
        let filter = [
            load(4),
            equal(arch, 1, 0),
            result(KILL_PROCESS),
            load(0),
            Instruction(0x35, 0, 1, 0x4000_0000),
            result(PERMISSION_DENIED),
            equal(socket, 5, 0),
            equal(IO_URING_SETUP, 4, 0),
            equal(PIDFD_GETFD, 3, 0),
            equal(socket_pair, 0, 3),
            load(16),
            equal(UNIX, 1, 0),
            result(PERMISSION_DENIED),
            result(ALLOW),
        ];
        let program = Program {
            length: filter.len() as u16,
            instructions: filter.as_ptr(),
        };
        if unsafe { prctl(22, 2usize, &raw const program, 0usize, 0usize) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn permit(ruleset: &OwnedFd, parent: c_int, access: u64) -> io::Result<()> {
        let path = PathBeneath { access, parent };
        let result = unsafe {
            syscall(
                ADD_RULE,
                ruleset.as_raw_fd(),
                PATH_BENEATH,
                &raw const path,
                0u32,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn strict_sandbox_network_refuses_tcp_and_udp_socket_creation() {
            unsafe extern "C" {
                fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
            }
            const CHILD: &str = "NOA_TEST_STRICT_SANDBOX_CHILD";
            if std::env::var_os(CHILD).is_some() {
                for kind in [1, 2] {
                    assert_eq!(unsafe { socket(2, kind, 0) }, -1);
                    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(13));
                }
                assert!(std::os::unix::net::UnixStream::pair().is_ok());
                return;
            }
            for kind in [1, 2] {
                let fd = unsafe { socket(2, kind, 0) };
                if fd < 0 {
                    assert_ne!(io::Error::last_os_error().raw_os_error(), Some(13));
                } else {
                    drop(unsafe { OwnedFd::from_raw_fd(fd) });
                }
            }
            let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
            let policy = BashPolicy {
                block_network_sockets: true,
                ..BashPolicy::default()
            };
            let output = bash(PermissionMode::ReadOnly, &cwd, &[], &policy, None)
                .unwrap()
                .into_std()
                .args(["--noprofile", "--norc", "-c", "exec \"$1\" --exact \"$2\"", "--"])
                .arg(std::env::current_exe().unwrap())
                .arg("sandbox::linux::tests::strict_sandbox_network_refuses_tcp_and_udp_socket_creation")
                .env_clear()
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
    }
}

#[cfg(all(
    test,
    any(
        target_os = "macos",
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )
))]
mod message_tests {
    use super::*;

    #[test]
    fn sandboxed_bash_reports_errors_in_untranslated_messages() {
        let workspace = tempfile::tempdir().unwrap();
        let sandboxed = bash(
            PermissionMode::WorkspaceWrite,
            workspace.path(),
            &[],
            &ProtectedPaths::default(),
            &BashPolicy::default(),
            None,
        )
        .unwrap();
        assert!(
            sandboxed
                .as_std()
                .get_envs()
                .any(|(name, value)| name == "LANGUAGE" && value == Some("en".as_ref()))
        );
        let full = bash(
            PermissionMode::Full,
            workspace.path(),
            &[],
            &ProtectedPaths::default(),
            &BashPolicy::default(),
            None,
        )
        .unwrap();
        assert!(full.as_std().get_envs().all(|(name, _)| name != "LANGUAGE"));
    }

    #[test]
    fn resolve_shell_binary_accepts_executable_bash_or_zsh_and_rejects_others() {
        let dir = tempfile::tempdir().unwrap();
        let zsh = dir.path().join("zsh");
        crate::subprocess::write_executable(&zsh, "#!/bin/sh\n").unwrap();
        assert_eq!(resolve_shell_binary(zsh.to_str().unwrap()), Some(zsh));

        let fish = dir.path().join("fish");
        crate::subprocess::write_executable(&fish, "#!/bin/sh\n").unwrap();
        assert_eq!(resolve_shell_binary(fish.to_str().unwrap()), None);

        let nonexec = dir.path().join("bash");
        std::fs::write(&nonexec, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&nonexec, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(resolve_shell_binary(nonexec.to_str().unwrap()), None);
        assert_eq!(resolve_shell_binary("/nonexistent/path/bash"), None);
    }
}
