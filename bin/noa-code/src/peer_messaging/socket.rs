use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noa_code_tools::hooks::PeerSocket;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::{JoinHandle, JoinSet};

use super::{MAX_FRAME_BYTES, SYSTEM_TEMPORARY_DIRECTORY, Session};
use crate::{managed_sessions, settings};

pub(super) struct Socket {
    pub(super) contact: Arc<PeerSocket>,
    pub(super) _directory: noa_code_tools::TempDir,
    pub(super) task: JoinHandle<()>,
}

impl Socket {
    pub(super) fn bind(session: &Arc<Session>) -> io::Result<Self> {
        let uid = noa_code_core::effective_uid();
        let fallback = Path::new(SYSTEM_TEMPORARY_DIRECTORY).join(format!("noa-code-socks-{uid}"));
        let (directory, listener) = bind_inbox_socket(
            &noa_code_core::internal_temp_dir(),
            &fallback,
            uid,
            |path| UnixListener::bind(path),
        )?;
        let contact = Arc::new(PeerSocket::new(
            directory.path().join("peer.sock"),
            managed_sessions::random_session_id()?,
        ));
        let area = Arc::downgrade(session);
        let authenticator = contact.clone();
        let task = tokio::spawn(async move {
            let mut clients = JoinSet::new();
            loop {
                tokio::select! {
                    connected = listener.accept(), if clients.len() < 16 => {
                        let Ok((stream, _)) = connected else { break };
                        if let Ok(peer) = stream.peer_cred()
                            && peer.uid() == uid
                        {
                            #[cfg(target_os = "linux")]
                            let own_process = peer.pid().is_some_and(is_own_process);
                            #[cfg(not(target_os = "linux"))]
                            let own_process = false;
                            let area = area.clone();
                            let contact = authenticator.clone();
                            clients.spawn(async move {
                                let mut stream = BufReader::new(stream);
                                if let Ok(Ok((frame, authenticated))) =
                                    tokio::time::timeout(Duration::from_secs(30), read_socket_message(&mut stream, &contact)).await
                                    && let Some(session) = area.upgrade()
                                {
                                    let _ = session.receive_frame(frame, own_process || authenticated);
                                }
                            });
                        }
                    }
                    _ = clients.join_next(), if !clients.is_empty() => {}
                }
            }
        });
        Ok(Self {
            contact,
            _directory: directory,
            task,
        })
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) fn bind_inbox_socket<T>(
    temporary: &Path,
    fallback: &Path,
    uid: u32,
    bind: impl Fn(&Path) -> io::Result<T>,
) -> io::Result<(noa_code_tools::TempDir, T)> {
    let in_directory = |base: PathBuf| {
        let directory = noa_code_tools::private_tempdir_in(&base)?;
        let socket = bind(&directory.path().join("peer.sock"))?;
        Ok((directory, socket))
    };
    match trusted_socket_directory(temporary, uid).and_then(in_directory) {
        Ok(socket) => Ok(socket),
        Err(primary_error) => private_socket_directory(fallback, uid)
            .and_then(in_directory)
            .map_err(|fallback_error| {
                io::Error::new(
                    fallback_error.kind(),
                    format!(
                        "temporary directory {}: {primary_error}; fallback directory {}: {fallback_error}",
                        temporary.display(),
                        fallback.display(),
                    ),
                )
            }),
    }
}

fn trusted_socket_directory(directory: &Path, uid: u32) -> io::Result<PathBuf> {
    let resolved = directory.canonicalize()?;
    let system_temporary = Path::new(SYSTEM_TEMPORARY_DIRECTORY).canonicalize().ok();
    let root_uid = fs::metadata("/")?.uid();
    let ancestors: Vec<_> = resolved.ancestors().collect();
    for path in ancestors.into_iter().rev() {
        let metadata = path.symlink_metadata()?;
        let owner = metadata.uid();
        let owned = owner == uid
            || owner == 0
            || (owner == root_uid
                && (path == Path::new("/") || system_temporary.as_deref() == Some(path)));
        if !metadata.is_dir()
            || !owned
            || (metadata.mode() & 0o022 != 0 && metadata.mode() & 0o1000 == 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("Unsafe socket directory {}", path.display()),
            ));
        }
    }
    Ok(resolved)
}

fn private_socket_directory(directory: &Path, uid: u32) -> io::Result<PathBuf> {
    let parent =
        trusted_socket_directory(directory.parent().expect("socket directory parent"), uid)?;
    let directory = parent.join(directory.file_name().expect("socket directory name"));
    match DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    settings::private_directory(&directory)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Fallback socket directory must be private and owned by this user",
        )
    })
}

pub(super) async fn read_frame(
    reader: &mut BufReader<impl AsyncRead + Unpin>,
) -> io::Result<Value> {
    let mut frame = Vec::new();
    reader
        .take(MAX_FRAME_BYTES as u64 + 1)
        .read_until(b'\n', &mut frame)
        .await?;
    if frame.len() > MAX_FRAME_BYTES || !frame.ends_with(b"\n") {
        return Err(io::Error::other(
            "Expected one bounded newline-terminated message",
        ));
    }
    serde_json::from_slice(&frame).map_err(io::Error::other)
}

pub(super) async fn read_socket_message(
    reader: &mut BufReader<impl AsyncRead + Unpin>,
    contact: &PeerSocket,
) -> io::Result<(Value, bool)> {
    let first = read_frame(reader).await?;
    if first["type"] != "auth" {
        return Ok((first, false));
    }
    if first["token"]
        .as_str()
        .is_some_and(|token| contact.matches_token(token))
    {
        return Ok((read_frame(reader).await?, true));
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Invalid peer socket token",
    ))
}

#[cfg(target_os = "linux")]
fn is_own_process(mut pid: i32) -> bool {
    let session = std::process::id();
    if !fs::read_link("/proc/self").is_ok_and(|path| path == Path::new(&session.to_string())) {
        return false;
    }
    let Ok(session) = i32::try_from(session) else {
        return false;
    };
    if session == 1 {
        return false;
    }
    for _ in 0..64 {
        if pid == session {
            return true;
        }
        if pid <= 1 {
            break;
        }
        let Some(parent) = fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find_map(|line| line.strip_prefix("PPid:"))?
                    .trim()
                    .parse()
                    .ok()
            })
        else {
            break;
        };
        pid = parent;
    }
    false
}
