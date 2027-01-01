use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::{Instance, Registration, managed_sessions};
use crate::pty::O_NONBLOCK;

fn path(instance: &Instance, nonce: &str) -> io::Result<PathBuf> {
    let nonce = managed_sessions::parse_session_id(nonce).map_err(io::Error::other)?;
    Ok(instance.path(&format!("gateway-{nonce}")))
}

fn open_pipe(path: &Path, write: bool) -> io::Result<File> {
    let expected = fs::symlink_metadata(path)?;
    if !expected.file_type().is_fifo() || expected.mode() & 0o077 != 0 {
        return Err(io::Error::other("Expected a private supervisor pipe."));
    }
    let pipe = OpenOptions::new()
        .read(!write)
        .write(write)
        .custom_flags(O_NONBLOCK)
        .open(path)?;
    let actual = pipe.metadata()?;
    if (expected.dev(), expected.ino()) != (actual.dev(), actual.ino())
        || !actual.file_type().is_fifo()
    {
        return Err(io::Error::other("The supervisor pipe was replaced."));
    }
    Ok(pipe)
}

pub(super) struct Transfer<'a> {
    _path: Registration,
    _reader: File,
    writer: Option<File>,
    pending: &'a [u8],
}

impl<'a> Transfer<'a> {
    pub(super) fn new(instance: &Instance, nonce: &str, gateway: &'a OsStr) -> io::Result<Self> {
        let path = path(instance, nonce)?;
        crate::background_sessions::create_private_fifo(&path)?;
        let registration = Registration(path);
        let reader = open_pipe(&registration.0, false)?;
        let writer = open_pipe(&registration.0, true)?;
        Ok(Self {
            _path: registration,
            _reader: reader,
            writer: Some(writer),
            pending: gateway.as_bytes(),
        })
    }

    pub(super) fn send(&mut self) -> io::Result<()> {
        if let Some(writer) = &mut self.writer {
            match writer.write(self.pending) {
                Ok(written) => self.pending = &self.pending[written..],
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => return Err(error),
            }
            if self.pending.is_empty() {
                self.writer = None;
            }
        }
        Ok(())
    }
}

pub(super) struct Comparison {
    nonce: String,
    reader: File,
    received: Vec<u8>,
}

impl Comparison {
    pub(super) fn poll(
        pending: &mut Option<Self>,
        instance: &Instance,
        nonce: &str,
        expected: Option<&OsStr>,
    ) -> io::Result<Option<bool>> {
        let Some(expected) = expected.map(OsStrExt::as_bytes) else {
            return Ok(Some(false));
        };
        if pending.as_ref().is_none_or(|reader| reader.nonce != nonce) {
            *pending = Some(Self {
                nonce: nonce.to_owned(),
                reader: open_pipe(&path(instance, nonce)?, false)?,
                received: Vec::new(),
            });
        }
        let probe = pending.as_mut().expect("gateway comparison");
        let left = expected.len() + 1 - probe.received.len();
        match (&mut probe.reader)
            .take(left as u64)
            .read_to_end(&mut probe.received)
        {
            Ok(_) => Ok(Some(probe.received == expected)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error),
        }
    }
}
