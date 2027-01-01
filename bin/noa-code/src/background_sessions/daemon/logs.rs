use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::{fs, io};

use super::POLL;
use crate::pty::O_NONBLOCK;

pub(super) fn open_log(path: &Path, append: bool) -> io::Result<File> {
    let open = || -> io::Result<File> {
        match fs::metadata(path) {
            Ok(metadata) if !metadata.is_file() => {
                return Err(io::Error::other("Expected a regular file"));
            }
            Ok(_) => (),
            Err(error) if append && error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        let file = OpenOptions::new()
            .read(!append)
            .append(append)
            .create(append)
            .mode(0o600)
            .custom_flags(O_NONBLOCK)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("Expected a regular file"));
        }
        Ok(file)
    };
    open().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "Cannot open daemon log {}: {error}",
                crate::tui::safe_text(&path.to_string_lossy())
            ),
        )
    })
}

fn seek_to_last_lines(file: &mut File, count: usize) -> io::Result<u64> {
    let end = file.metadata()?.len();
    let mut position = end;
    let mut remaining = count;
    let mut buffer = [0; 8192];
    while position > 0 {
        let start = position.saturating_sub(buffer.len() as u64);
        file.seek(SeekFrom::Start(start))?;
        let n = file.read(&mut buffer[..(position - start) as usize])?;
        for index in (0..n).rev() {
            let offset = start + index as u64;
            if buffer[index] == b'\n' && offset + 1 < end {
                remaining -= 1;
                if remaining == 0 {
                    return file.seek(SeekFrom::Start(offset + 1));
                }
            }
        }
        position = start;
    }
    file.seek(SeekFrom::Start(0))
}

pub(super) fn logs(path: &Path) -> io::Result<()> {
    let mut file = open_log(path, false)?;
    let mut offset = seek_to_last_lines(&mut file, 10)?;
    let mut stdout = io::stdout().lock();
    loop {
        if file.metadata()?.len() < offset {
            offset = file.seek(SeekFrom::Start(0))?;
        }
        offset += io::copy(&mut file, &mut stdout)?;
        stdout.flush()?;
        std::thread::sleep(POLL);
    }
}
