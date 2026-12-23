use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Read, Seek};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};

use super::{SessionAgent, SessionConfig, field, invalid, write_record};

pub(super) fn copy_prefix(
    source: &mut File,
    length: u64,
    path: &Path,
    trailing_records: &[Value],
) -> io::Result<FileLock> {
    source.rewind()?;
    let (file, ()) = new_session_file(path, |file| {
        if io::copy(&mut source.take(length), file)? != length {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete session copy",
            ));
        }
        for record in trailing_records {
            write_record(file, record)?;
        }
        file.sync_data()
    })?;
    Ok(file)
}

pub(super) fn new_session_file<T>(
    path: &Path,
    initialize: impl FnOnce(&mut File) -> io::Result<T>,
) -> io::Result<(FileLock, T)> {
    let (temporary, file) = unpublished_file(path)?;
    let created = FileLock::try_exclusive(file)
        .map_err(io::Error::from)
        .and_then(|mut file| {
            let value = initialize(&mut file)?;
            std::fs::hard_link(&temporary, path)?;
            Ok((file, value))
        });
    std::fs::remove_file(&temporary)?;
    created
}

fn unpublished_file(destination: &Path) -> io::Result<(PathBuf, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            destination.with_file_name(format!(".noa-session-{}-{next}.tmp", std::process::id()));
        match OpenOptions::new()
            .create_new(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

pub(super) fn private_file(path: &Path, options: &OpenOptions) -> io::Result<File> {
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(invalid("session path must name a regular file"));
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() || file.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "session must be a private regular file",
        ));
    }
    Ok(file)
}

pub(super) fn read_header(
    reader: &mut impl BufRead,
) -> io::Result<(SessionConfig, u64, bool, bool)> {
    let mut line = Vec::new();
    let complete_bytes = reader.read_until(b'\n', &mut line)? as u64;
    if line.last() != Some(&b'\n') {
        return Err(invalid("empty or incomplete session header"));
    }
    let header: Value = serde_json::from_slice(&line)?;
    if header["version"] != 1 {
        return Err(invalid("unsupported session version"));
    }
    let config = SessionConfig {
        cwd: field(&header, "cwd")?.into(),
        provider: field(&header, "provider")?.into(),
        model: field(&header, "model")?.into(),
        effort: field(&header, "effort")?.into(),
        permissions: field(&header, "permissions")?.into(),
        compaction: header["compaction"]
            .as_bool()
            .ok_or_else(|| invalid("missing session compaction setting"))?,
        system: field(&header, "system")?.into(),
        agent: SessionAgent::decode(&header["agent"])?,
    };
    let system_prompt_unrecorded = match &header["system_prompt_unrecorded"] {
        Value::Null => false,
        Value::Bool(unrecorded) => *unrecorded,
        _ => return Err(invalid("invalid system prompt recording state")),
    };
    let code_mode = match &header["code_mode"] {
        Value::Null => false,
        Value::Bool(enabled) => *enabled,
        _ => return Err(invalid("invalid code_mode state")),
    };
    Ok((config, complete_bytes, system_prompt_unrecorded, code_mode))
}

pub(super) fn session_header(
    config: &SessionConfig,
    system_prompt_unrecorded: bool,
    code_mode: bool,
) -> io::Result<Value> {
    let cwd = config
        .cwd
        .to_str()
        .ok_or_else(|| invalid("session working directory must be UTF-8"))?;
    let mut header = json!({
        "version": 1, "cwd": cwd, "provider": config.provider, "model": config.model,
        "effort": config.effort, "permissions": config.permissions,
        "compaction": config.compaction, "system": config.system,
    });
    if let Some(agent) = &config.agent {
        header["agent"] = agent.encode();
    }
    if system_prompt_unrecorded {
        header["system_prompt_unrecorded"] = true.into();
    }
    if code_mode {
        header["code_mode"] = true.into();
    }
    Ok(header)
}
