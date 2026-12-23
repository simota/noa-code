use std::collections::VecDeque;
use std::ffi::{c_int, c_short, c_ulong};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitCode};

use crossterm::execute;
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use serde_json::json;

use super::{Frames, Job};

use crate::pty::{POLLIN, POLLOUT, PollFd, Size, TIOCSWINSZ, checked, ioctl, open_pty, poll};

const SIGKILL: c_int = 9;
const EIO: c_int = 5;
const OUTPUT_LIMIT: u64 = 5_000_000_000;

#[cfg(target_os = "macos")]
const TIOCSCTTY: c_ulong = 0x2000_7461;
#[cfg(not(target_os = "macos"))]
const TIOCSCTTY: c_ulong = 0x540e;

unsafe extern "C" {
    fn kill(pid: c_int, signal: c_int) -> c_int;
    fn setsid() -> c_int;
}

fn ready(fd: RawFd, events: c_short, timeout: c_int) -> io::Result<bool> {
    let mut descriptor = PollFd {
        fd,
        events,
        returned: 0,
    };
    match checked(unsafe { poll(&mut descriptor, 1, timeout) }) {
        Ok(count) => Ok(count > 0),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(false),
        Err(error) => Err(error),
    }
}

struct Host {
    child: Child,
    terminal: File,
}

impl Host {
    fn start(job: &Job, script: &str) -> io::Result<Self> {
        let (terminal, slave) = open_pty(&Size {
            columns: 80,
            rows: 24,
            ..Size::default()
        })?;
        let mut command = Command::new("bash");
        command
            .args(["-c", script])
            .current_dir(job.cwd()?)
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("CLAUDE_CODE_SESSION_ACCESS_TOKEN")
            .env_remove("AWS_BEARER_TOKEN_BEDROCK")
            .env_remove("ANTHROPIC_AWS_API_KEY")
            .env_remove("ANTHROPIC_IDENTITY_TOKEN")
            .env_remove("ANTHROPIC_IDENTITY_TOKEN_FILE")
            .env_remove("ANTHROPIC_FOUNDRY_API_KEY")
            .env_remove("ANTHROPIC_FOUNDRY_AUTH_TOKEN")
            .env_remove("OPENAI_API_KEY")
            .env_remove("TYPESAFE_API_KEY")
            .env_remove("BASH_ENV")
            .env_remove("ENV")
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave);
        unsafe {
            command.pre_exec(|| {
                checked(setsid())?;
                checked(ioctl(0, TIOCSCTTY, 0))?;
                Ok(())
            });
        }
        Ok(Self {
            child: command.spawn()?,
            terminal,
        })
    }

    fn resize(&self, columns: u16, rows: u16) -> io::Result<()> {
        checked(unsafe {
            ioctl(
                self.terminal.as_raw_fd(),
                TIOCSWINSZ,
                &Size {
                    columns,
                    rows,
                    ..Size::default()
                },
            )
        })
        .map(|_| ())
    }

    fn copy_output(&mut self, output: &mut File, bytes: &mut u64) -> io::Result<bool> {
        let mut buffer = [0u8; 8192];
        for _ in 0..32 {
            match self.terminal.read(&mut buffer) {
                Ok(0) => return Ok(false),
                Ok(count) => {
                    *bytes += count as u64;
                    if *bytes > OUTPUT_LIMIT {
                        return Err(io::Error::other("Shell output exceeded 5 GB."));
                    }
                    output.write_all(&buffer[..count])?;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(true),
                Err(error) if error.raw_os_error() == Some(EIO) => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if self.child.try_wait().is_ok_and(|status| status.is_none()) {
            if let Ok(pid) = i32::try_from(self.child.id()) {
                unsafe { kill(-pid, SIGKILL) };
            }
            let _ = self.child.wait();
        }
    }
}

pub(super) fn run(job: &Job, script: &str) -> io::Result<ExitCode> {
    let mut host = Host::start(job, script)?;
    let mut input = Frames::new(File::open(job.input_path())?);
    let mut output = OpenOptions::new().append(true).open(job.path("terminal"))?;
    let mut pending = VecDeque::new();
    let mut bytes = 0;
    loop {
        if job.path("stop").is_file() {
            return Ok(ExitCode::SUCCESS);
        }
        if let Some(status) = host.child.try_wait()? {
            for _ in 0..16 {
                if !host.copy_output(&mut output, &mut bytes)?
                    || !ready(host.terminal.as_raw_fd(), POLLIN, 0)?
                {
                    break;
                }
            }
            return Ok(status
                .code()
                .and_then(|code| u8::try_from(code).ok())
                .map_or(ExitCode::FAILURE, ExitCode::from));
        }
        for _ in 0..64 {
            if pending.len() >= 64 * 1024 {
                break;
            }
            let Some(frame) = input.next()? else { break };
            match frame["type"].as_str() {
                Some("shell_input") => {
                    if let Some(bytes) = frame["bytes"].as_array() {
                        pending.extend(
                            bytes.iter().filter_map(|byte| {
                                byte.as_u64().and_then(|n| u8::try_from(n).ok())
                            }),
                        );
                    }
                }
                Some("shell_resize") => {
                    let size = |field: &str| {
                        frame[field]
                            .as_u64()
                            .and_then(|n| u16::try_from(n).ok())
                            .filter(|n| *n > 0)
                    };
                    if let (Some(columns), Some(rows)) = (size("columns"), size("rows")) {
                        host.resize(columns, rows)?;
                    }
                }
                _ => (),
            }
        }
        if !pending.is_empty() {
            match host.terminal.write(pending.make_contiguous()) {
                Ok(count) => {
                    pending.drain(..count);
                }
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock
                        || error.raw_os_error() == Some(EIO) => {}
                Err(error) => return Err(error),
            }
        }
        if host.copy_output(&mut output, &mut bytes)? {
            ready(
                host.terminal.as_raw_fd(),
                POLLIN | if pending.is_empty() { 0 } else { POLLOUT },
                50,
            )?;
        } else {
            std::thread::sleep(super::POLL);
        }
    }
}

pub(super) fn send(job: &Job, bytes: &[u8]) -> io::Result<()> {
    job.send(&json!({"type":"shell_input", "bytes": bytes}))
}

pub(super) fn preview(job: &Job) -> io::Result<String> {
    let mut file = File::open(job.path("terminal"))?;
    let length = file.metadata()?.len();
    let start = length.saturating_sub(64 * 1024);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(length - start).read_to_end(&mut bytes)?;
    Ok(plain_terminal_text(&String::from_utf8_lossy(&bytes)))
}

fn plain_terminal_text(text: &str) -> String {
    let mut characters = text.chars();
    let mut plain = String::new();
    while let Some(character) = characters.next() {
        match character {
            '\x1b' => match characters.next() {
                Some('[') => {
                    while characters
                        .next()
                        .is_some_and(|ch| !('@'..='~').contains(&ch))
                    {}
                }
                Some(']' | 'P' | '^' | '_') => {
                    while let Some(ch) = characters.next() {
                        if ch == '\x07' || ch == '\x1b' && characters.next() == Some('\\') {
                            break;
                        }
                    }
                }
                _ => (),
            },
            '\n' | '\t' => plain.push(character),
            _ if !character.is_control() => plain.push(character),
            _ => (),
        }
    }
    plain
}

struct Screen;

impl Screen {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let screen = Self;
        execute!(io::stderr(), EnterAlternateScreen)?;
        Ok(screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stderr(), LeaveAlternateScreen, crossterm::cursor::Show);
        let _ = terminal::disable_raw_mode();
    }
}

pub(super) fn attach(job: &Job) -> io::Result<()> {
    let _screen = Screen::enter()?;
    let mut terminal = File::open(job.path("terminal"))?;
    let mut output = io::stderr().lock();
    output.write_all(b"Ctrl+Z to detach\r\n")?;
    let mut input = io::stdin().lock();
    let mut received = [0u8; 4096];
    let mut last_size = None;
    let mut finished = false;
    loop {
        let mut printed = false;
        for _ in 0..32 {
            let count = terminal.read(&mut received)?;
            if count == 0 {
                break;
            }
            output.write_all(&received[..count])?;
            printed = true;
        }
        let active = job.active()?;
        if !active && !finished && !printed {
            output.write_all(b"\r\nShell job exited. Ctrl+Z to close.\r\n")?;
            finished = true;
        }
        output.flush()?;
        if active
            && let Ok(size) = terminal::size()
            && size.0 > 0
            && size.1 > 0
            && last_size != Some(size)
        {
            job.send(&json!({"type":"shell_resize", "columns":size.0, "rows":size.1}))?;
            last_size = Some(size);
        }
        if ready(input.as_raw_fd(), POLLIN, 50)? {
            let count = input.read(&mut received)?;
            if count == 0 {
                return Ok(());
            }
            let detach = received[..count].iter().position(|byte| *byte == 0x1a);
            let end = detach.unwrap_or(count);
            if active && end > 0 {
                send(job, &received[..end])?;
            }
            if detach.is_some() {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::plain_terminal_text;

    #[test]
    fn shell_preview_removes_terminal_control_sequences() {
        assert_eq!(
            plain_terminal_text("hello\x1b[31m world\x1b[0m\r\n\x1b]0;title\x07visible"),
            "hello world\nvisible"
        );
    }
}
