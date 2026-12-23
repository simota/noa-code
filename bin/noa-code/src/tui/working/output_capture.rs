use crate::pty::{self, F_GETFL, F_SETFL, O_NONBLOCK, Size, TIOCSWINSZ, checked, fcntl, ioctl};
use std::ffi::c_int;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Mutex, OnceLock};

unsafe extern "C" {
    fn dup(fd: c_int) -> c_int;
    fn dup2(source: c_int, target: c_int) -> c_int;
}

const STDOUT: c_int = 1;

static TERMINAL: Mutex<Option<OwnedFd>> = Mutex::new(None);
static SINK: OnceLock<File> = OnceLock::new();

pub(super) struct DiscardedOutput;

impl DiscardedOutput {
    pub(super) fn start() -> io::Result<Self> {
        let mut terminal = TERMINAL.lock().expect("discarded output lock");
        if terminal.is_none() {
            let (columns, rows) = crate::tui::input_mode::prompt_size();
            let size = Size {
                rows,
                columns,
                ..Size::default()
            };
            let sink = match SINK.get() {
                Some(sink) => sink,
                None => {
                    let opened = open_sink(&size)?;
                    SINK.get_or_init(|| opened)
                }
            };
            checked(unsafe { ioctl(sink.as_raw_fd(), TIOCSWINSZ, &size) })?;
            io::stdout().flush()?;
            let saved = checked(unsafe { dup(STDOUT) })?;
            let saved = unsafe { OwnedFd::from_raw_fd(saved) };
            checked(unsafe { dup2(sink.as_raw_fd(), STDOUT) })?;
            *terminal = Some(saved);
        }
        Ok(Self)
    }
}

fn open_sink(size: &Size) -> io::Result<File> {
    let (mut master, slave) = pty::open_pty(size)?;
    let flags = checked(unsafe { fcntl(master.as_raw_fd(), F_GETFL) })?;
    checked(unsafe { fcntl(master.as_raw_fd(), F_SETFL, flags & !O_NONBLOCK) })?;
    std::thread::Builder::new()
        .name("discarded-output".into())
        .spawn(move || {
            let mut buffer = [0; 8192];
            while matches!(master.read(&mut buffer), Ok(read) if read > 0) {}
        })?;
    Ok(slave)
}

impl Drop for DiscardedOutput {
    fn drop(&mut self) {
        let _ = restore();
    }
}

pub(super) fn restore() -> io::Result<()> {
    let mut terminal = TERMINAL.lock().expect("discarded output lock");
    let Some(saved) = terminal.take() else {
        return Ok(());
    };
    let flushed = io::stdout().flush();
    checked(unsafe { dup2(saved.as_raw_fd(), STDOUT) })?;
    flushed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::IsTerminal;
    use std::os::unix::fs::MetadataExt;

    fn stdout_device() -> (u64, u64) {
        let metadata = std::fs::metadata("/dev/fd/1").unwrap();
        (metadata.rdev(), metadata.ino())
    }

    #[test]
    fn discarded_output_keeps_stdout_a_terminal_until_restored() {
        let before = stdout_device();
        let discarded = DiscardedOutput::start().unwrap();
        let sink = SINK.get().unwrap().metadata().unwrap();
        assert_eq!(stdout_device(), (sink.rdev(), sink.ino()));
        assert!(io::stdout().is_terminal());
        io::stdout().write_all(&[b'x'; 65536]).unwrap();
        io::stdout().flush().unwrap();
        restore().unwrap();
        assert_eq!(stdout_device(), before);
        drop(discarded);
        assert_eq!(stdout_device(), before);
    }
}
