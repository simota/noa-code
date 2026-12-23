use std::collections::VecDeque;
use std::ffi::{CStr, OsStr, c_char, c_int, c_ulong, c_void};
use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use crate::pty::{
    self, O_NONBLOCK, POLLIN, POLLOUT, PollFd, Size, TIOCSWINSZ, checked, ioctl, poll,
};
#[cfg(test)]
use crate::pty::{F_GETFL, F_SETFL, fcntl};

pub(crate) const VARIABLE: &str = "CLAUDE_CODE_NONBLOCKING_STDOUT";
const FLUSH_DEADLINE: Duration = Duration::from_secs(2);
const IDLE_POLL_MS: c_int = 250;
const DRAIN_POLL_MS: c_int = 20;
const READS_PER_WAKE: usize = 64;

const RUNNING: u8 = 0;
const DRAINING: u8 = 1;
const ABANDONED: u8 = 2;

const TCSANOW: c_int = 0;

#[cfg(target_os = "macos")]
const O_NOCTTY: c_int = 0x20000;
#[cfg(not(target_os = "macos"))]
const O_NOCTTY: c_int = 0o400;
#[cfg(target_os = "macos")]
const TIOCGWINSZ: c_ulong = 0x4008_7468;
#[cfg(not(target_os = "macos"))]
const TIOCGWINSZ: c_ulong = 0x5413;

unsafe extern "C" {
    fn atexit(callback: extern "C" fn()) -> c_int;
    fn cfmakeraw(termios: *mut c_void);
    fn dup2(source: c_int, target: c_int) -> c_int;
    fn tcgetattr(fd: c_int, termios: *mut c_void) -> c_int;
    fn tcsetattr(fd: c_int, action: c_int, termios: *const c_void) -> c_int;
    fn ttyname_r(fd: c_int, name: *mut c_char, length: usize) -> c_int;
}

static ACTIVE: OnceLock<Mutex<Option<Relay>>> = OnceLock::new();

pub(crate) fn requested(value: Option<&str>, terminal: bool) -> bool {
    terminal && value.is_some_and(crate::settings::enabled_switch)
}

pub(crate) fn install() {
    let value = std::env::var(VARIABLE).ok();
    if !requested(value.as_deref(), io::stdout().is_terminal()) {
        return;
    }
    if let Err(error) = io::stdout().flush() {
        eprintln!("{VARIABLE}: terminal output stays blocking: {error}");
        return;
    }
    match Relay::start(io::stdout().as_raw_fd()) {
        Ok(relay) => {
            if ACTIVE.set(Mutex::new(Some(relay))).is_ok() {
                unsafe { atexit(finish_at_exit) };
            }
        }
        Err(error) => eprintln!("{VARIABLE}: terminal output stays blocking: {error}"),
    }
}

extern "C" fn finish_at_exit() {
    if let Some(active) = ACTIVE.get()
        && let Ok(mut relay) = active.lock()
        && let Some(relay) = relay.take()
    {
        relay.finish(FLUSH_DEADLINE);
    }
}

fn terminal_path(fd: RawFd) -> io::Result<PathBuf> {
    let mut name = [0 as c_char; 1024];
    let status = unsafe { ttyname_r(fd, name.as_mut_ptr(), name.len()) };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    let name = unsafe { CStr::from_ptr(name.as_ptr()) };
    Ok(PathBuf::from(OsStr::from_bytes(name.to_bytes())))
}

fn window_size(fd: RawFd) -> io::Result<Size> {
    let mut size = Size::default();
    checked(unsafe { ioctl(fd, TIOCGWINSZ, &mut size) })?;
    Ok(size)
}

fn open_raw_pty(size: &Size) -> io::Result<(File, File)> {
    let (master, slave) = pty::open_pty(size)?;
    let mut attributes = [0u64; 32];
    checked(unsafe { tcgetattr(slave.as_raw_fd(), attributes.as_mut_ptr().cast()) })?;
    unsafe { cfmakeraw(attributes.as_mut_ptr().cast()) };
    checked(unsafe { tcsetattr(slave.as_raw_fd(), TCSANOW, attributes.as_ptr().cast()) })?;
    Ok((master, slave))
}

struct Relay {
    target: RawFd,
    original: OwnedFd,
    state: Arc<AtomicU8>,
    done: mpsc::Receiver<()>,
}

impl Relay {
    fn start(target: RawFd) -> io::Result<Self> {
        let terminal = OpenOptions::new()
            .write(true)
            .custom_flags(O_NONBLOCK | O_NOCTTY)
            .open(terminal_path(target)?)?;
        let size = window_size(terminal.as_raw_fd())?;
        let (master, slave) = open_raw_pty(&size)?;
        let original = unsafe { BorrowedFd::borrow_raw(target) }.try_clone_to_owned()?;
        let state = Arc::new(AtomicU8::new(RUNNING));
        let (finished, done) = mpsc::channel();
        let shared = Arc::clone(&state);
        std::thread::Builder::new()
            .name("nonblocking-stdout".into())
            .spawn(move || {
                relay(master, terminal, size, &shared);
                finished.send(()).ok();
            })?;
        checked(unsafe { dup2(slave.as_raw_fd(), target) })?;
        Ok(Self {
            target,
            original,
            state,
            done,
        })
    }

    fn finish(self, deadline: Duration) -> bool {
        unsafe { dup2(self.original.as_raw_fd(), self.target) };
        self.state.store(DRAINING, Ordering::Release);
        let flushed = self.done.recv_timeout(deadline).is_ok();
        if !flushed {
            self.state.store(ABANDONED, Ordering::Release);
        }
        flushed
    }
}

fn relay(mut master: File, mut terminal: File, mut size: Size, state: &AtomicU8) {
    let mut queue = VecDeque::new();
    let mut buffer = [0u8; 16 * 1024];
    let mut reading = true;
    let mut writing = true;
    loop {
        let phase = state.load(Ordering::Acquire);
        if phase == ABANDONED || !reading && queue.is_empty() {
            return;
        }
        let mut fds = [
            PollFd {
                fd: if reading { master.as_raw_fd() } else { -1 },
                events: POLLIN,
                returned: 0,
            },
            PollFd {
                fd: if queue.is_empty() {
                    -1
                } else {
                    terminal.as_raw_fd()
                },
                events: POLLOUT,
                returned: 0,
            },
        ];
        let timeout = if phase == DRAINING {
            DRAIN_POLL_MS
        } else {
            IDLE_POLL_MS
        };
        let ready = unsafe { poll(fds.as_mut_ptr(), 2, timeout) };
        if ready == 0 && phase == DRAINING && queue.is_empty() {
            return;
        }
        if let Ok(current) = window_size(terminal.as_raw_fd())
            && current != size
            && unsafe { ioctl(master.as_raw_fd(), TIOCSWINSZ, &current) } == 0
        {
            size = current;
        }
        if fds[0].returned != 0 {
            reading = read_available(&mut master, &mut queue, &mut buffer);
        }
        if !writing {
            queue.clear();
        } else if fds[1].returned != 0 {
            writing = write_available(&mut terminal, &mut queue);
        }
    }
}

fn read_available(master: &mut File, queue: &mut VecDeque<u8>, buffer: &mut [u8]) -> bool {
    for _ in 0..READS_PER_WAKE {
        match master.read(buffer) {
            Ok(0) => return false,
            Ok(count) => queue.extend(&buffer[..count]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return true,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    true
}

fn write_available(terminal: &mut File, queue: &mut VecDeque<u8>) -> bool {
    while !queue.is_empty() {
        match terminal.write(queue.as_slices().0) {
            Ok(0) => return true,
            Ok(count) => {
                queue.drain(..count);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return true,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => {
                queue.clear();
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const PAYLOAD: usize = 1024 * 1024;

    struct Terminal {
        reader: File,
        writer: File,
        path: PathBuf,
    }

    fn terminal() -> Terminal {
        let (reader, writer) = open_raw_pty(&Size {
            rows: 24,
            columns: 80,
            ..Size::default()
        })
        .unwrap();
        let flags = unsafe { fcntl(reader.as_raw_fd(), F_GETFL) };
        assert!(unsafe { fcntl(reader.as_raw_fd(), F_SETFL, flags & !O_NONBLOCK) } >= 0);
        let path = terminal_path(writer.as_raw_fd()).unwrap();
        Terminal {
            reader,
            writer,
            path,
        }
    }

    fn payload() -> Vec<u8> {
        (0..PAYLOAD)
            .map(|index| b'a' + (index % 26) as u8)
            .collect()
    }

    fn write_in_background(target: RawFd, bytes: Vec<u8>) -> mpsc::Receiver<io::Result<()>> {
        let mut output = File::from(
            unsafe { BorrowedFd::borrow_raw(target) }
                .try_clone_to_owned()
                .unwrap(),
        );
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || sender.send(output.write_all(&bytes)).ok());
        receiver
    }

    fn read_in_background(mut reader: File, length: usize) -> mpsc::Receiver<Vec<u8>> {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut received = Vec::new();
            let mut chunk = [0u8; 8192];
            while received.len() < length {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => received.extend_from_slice(&chunk[..count]),
                }
            }
            sender.send(received).ok();
        });
        receiver
    }

    #[test]
    fn the_relay_turns_on_only_for_an_enabled_switch_on_a_terminal() {
        assert!(requested(Some("1"), true));
        assert!(requested(Some("true"), true));
        assert!(!requested(Some("1"), false));
        assert!(!requested(Some("0"), true));
        assert!(!requested(Some(""), true));
        assert!(!requested(None, true));
    }

    #[test]
    fn a_paused_terminal_does_not_stall_writes_and_receives_them_in_order_later() {
        let terminal = terminal();
        let target = terminal.writer.as_raw_fd();
        let relay = Relay::start(target).unwrap();
        let target_fd = unsafe { BorrowedFd::borrow_raw(target) };
        assert!(target_fd.is_terminal());
        assert_ne!(terminal_path(target).unwrap(), terminal.path);

        let written = write_in_background(target, payload());
        written
            .recv_timeout(Duration::from_secs(10))
            .expect("writes stalled behind a paused terminal")
            .unwrap();

        let received = read_in_background(terminal.reader.try_clone().unwrap(), PAYLOAD);
        assert!(relay.finish(Duration::from_secs(10)));
        let received = received.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(received.len(), PAYLOAD);
        assert!(received == payload());
        assert_eq!(terminal_path(target).unwrap(), terminal.path);
    }

    #[test]
    fn finishing_on_a_stalled_terminal_gives_up_at_the_deadline_and_restores_the_descriptor() {
        let terminal = terminal();
        let target = terminal.writer.as_raw_fd();
        let relay = Relay::start(target).unwrap();
        write_in_background(target, payload())
            .recv_timeout(Duration::from_secs(10))
            .expect("writes stalled behind a paused terminal")
            .unwrap();

        let started = Instant::now();
        assert!(!relay.finish(Duration::from_millis(200)));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(terminal_path(target).unwrap(), terminal.path);
    }

    #[test]
    fn the_relay_copies_the_terminal_size_and_follows_a_resize() {
        let terminal = terminal();
        let target = terminal.writer.as_raw_fd();
        let relay = Relay::start(target).unwrap();
        let size = window_size(target).unwrap();
        assert_eq!((size.rows, size.columns), (24, 80));

        let resized = Size {
            rows: 40,
            columns: 120,
            ..Size::default()
        };
        assert_eq!(
            unsafe { ioctl(terminal.reader.as_raw_fd(), TIOCSWINSZ, &resized) },
            0
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while window_size(target).unwrap() != resized && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let size = window_size(target).unwrap();
        assert_eq!((size.rows, size.columns), (40, 120));
        assert!(relay.finish(Duration::from_secs(5)));
    }
}
