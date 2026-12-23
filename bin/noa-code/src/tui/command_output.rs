use crate::pty::{self, F_GETFL, F_SETFL, O_NONBLOCK, POLLIN, PollFd, Size, TIOCSWINSZ, checked};
use crate::tui::command_result::ResultLayout;
use crate::tui::report_text;
use crate::tui::text::{colors_enabled, safe_text, strip_terminal_escapes};
use crossterm::terminal;
use std::ffi::c_int;
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

unsafe extern "C" {
    fn dup2(source: c_int, target: c_int) -> c_int;
}

static RELAY: OnceLock<Relay> = OnceLock::new();
static CAPTURE: Mutex<Capture> = Mutex::new(Capture {
    enabled: false,
    terminal: Vec::new(),
});

struct Capture {
    enabled: bool,
    terminal: Vec<(c_int, OwnedFd)>,
}

struct Relay {
    sink: File,
    output: Arc<Mutex<RelayedOutput>>,
}

struct RelayedOutput {
    source: File,
    terminal: Option<File>,
    carriage_return: bool,
    recorded: Vec<u8>,
    layout: ResultLayout,
}

const PARTIAL_LINE_WAIT_MS: c_int = 30;

impl Relay {
    fn open() -> io::Result<Self> {
        let (source, sink) = pty::open_pty(&Size::default())?;
        let flags = checked(unsafe { pty::fcntl(source.as_raw_fd(), F_GETFL) })?;
        checked(unsafe { pty::fcntl(source.as_raw_fd(), F_SETFL, flags | O_NONBLOCK) })?;
        let waiting = source.try_clone()?;
        let output = Arc::new(Mutex::new(RelayedOutput {
            source,
            terminal: None,
            carriage_return: false,
            recorded: Vec::new(),
            layout: ResultLayout::default(),
        }));
        let relayed = output.clone();
        std::thread::Builder::new()
            .name("command-output".into())
            .spawn(move || {
                let mut ready = PollFd {
                    fd: waiting.as_raw_fd(),
                    events: POLLIN,
                    returned: 0,
                };
                let mut wait = -1;
                loop {
                    let count = unsafe { pty::poll(&mut ready, 1, wait) };
                    if count < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
                    {
                        return;
                    }
                    let mut output = relayed.lock().expect("command output");
                    if count == 0 {
                        output.release_partial_line();
                    }
                    output.drain();
                    wait = if output.layout.holds_partial_line() {
                        PARTIAL_LINE_WAIT_MS
                    } else {
                        -1
                    };
                }
            })?;
        Ok(Self { sink, output })
    }
}

impl RelayedOutput {
    fn drain(&mut self) {
        let mut buffer = [0; 4096];
        loop {
            match self.source.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => self.relay(&buffer[..read]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let escapes = self.layout.release_escapes();
        self.display(&escapes);
    }

    fn release_partial_line(&mut self) {
        let partial = self.layout.release();
        self.display(&partial);
    }

    fn display(&mut self, bytes: &[u8]) {
        if let Some(terminal) = &mut self.terminal {
            let _ = terminal.write_all(bytes);
        }
    }

    fn relay(&mut self, bytes: &[u8]) {
        if self.layout.close_open_question() {
            self.display(b"\n");
            self.recorded.push(b'\n');
        }
        let mut written = Vec::with_capacity(bytes.len() + 1);
        for &byte in bytes {
            if std::mem::take(&mut self.carriage_return) && byte != b'\n' {
                written.push(b'\r');
            }
            if byte == b'\r' {
                self.carriage_return = true;
            } else {
                written.push(byte);
            }
        }
        self.deliver(&written);
    }

    fn finish(&mut self) {
        self.drain();
        if std::mem::take(&mut self.carriage_return) {
            self.deliver(b"\r");
        }
        self.release_partial_line();
        self.layout.leave_open_question();
        self.terminal = None;
    }

    fn deliver(&mut self, bytes: &[u8]) {
        let laid_out = self.layout.push(bytes);
        self.display(&laid_out);
        self.recorded.extend_from_slice(bytes);
    }
}

impl Capture {
    fn begin(&mut self) -> io::Result<()> {
        if !self.enabled || !self.terminal.is_empty() || terminal::is_raw_mode_enabled()? {
            return Ok(());
        }
        let relay = match RELAY.get() {
            Some(relay) => relay,
            None => {
                let opened = Relay::open()?;
                RELAY.get_or_init(|| opened)
            }
        };
        let (columns, rows) = crate::tui::input_mode::prompt_size();
        let size = Size {
            rows,
            columns,
            ..Size::default()
        };
        checked(unsafe { pty::ioctl(relay.sink.as_raw_fd(), TIOCSWINSZ, &size) })?;
        io::stdout().flush()?;
        let terminal = File::from(io::stdout().as_fd().try_clone_to_owned()?);
        let mut output = relay.output.lock().expect("command output");
        output.layout.resize(columns, colors_enabled());
        output.terminal = Some(terminal);
        drop(output);
        let mut targets = vec![io::stdout().as_raw_fd()];
        if io::stderr().is_terminal() {
            targets.push(io::stderr().as_raw_fd());
        }
        for target in targets {
            let saved = unsafe { BorrowedFd::borrow_raw(target) }.try_clone_to_owned()?;
            checked(unsafe { dup2(relay.sink.as_raw_fd(), target) })?;
            self.terminal.push((target, saved));
        }
        Ok(())
    }

    fn pause(&mut self) -> io::Result<()> {
        if self.terminal.is_empty() {
            return Ok(());
        }
        let flushed = io::stdout().flush();
        for (target, saved) in self.terminal.drain(..) {
            checked(unsafe { dup2(saved.as_raw_fd(), target) })?;
        }
        if let Some(relay) = RELAY.get() {
            relay.output.lock().expect("command output").finish();
        }
        flushed
    }
}

pub(crate) struct CommandOutput {
    enclosing_capture: bool,
}

impl CommandOutput {
    pub(crate) fn start() -> io::Result<Self> {
        let mut capture = CAPTURE.lock().expect("command output capture");
        let enclosing_capture = std::mem::replace(&mut capture.enabled, true);
        let started = capture.begin();
        drop(capture);
        let output = Self { enclosing_capture };
        started.map(|()| output)
    }
}

impl Drop for CommandOutput {
    fn drop(&mut self) {
        let mut capture = CAPTURE.lock().expect("command output capture");
        capture.enabled = self.enclosing_capture;
        let _ = capture.pause();
        drop(capture);
        if !self.enclosing_capture {
            discard();
        }
    }
}

pub(crate) fn replace_process(command: &mut Command) -> io::Error {
    if let Err(error) = pause() {
        return error;
    }
    let failure = command.exec();
    let _ = resume();
    failure
}

pub(super) fn pause() -> io::Result<()> {
    CAPTURE.lock().expect("command output capture").pause()
}

pub(super) fn resume() -> io::Result<()> {
    CAPTURE.lock().expect("command output capture").begin()
}

pub(crate) fn take_command_row() -> Option<String> {
    let relay = RELAY.get()?;
    let mut output = relay.output.lock().expect("command output");
    output.layout.take_command_row()
}

pub(super) fn is_capturing() -> bool {
    let capture = CAPTURE.lock().expect("command output capture");
    !capture.terminal.is_empty()
}

pub(super) fn begin_input(input: &str) {
    if let Some(relay) = RELAY.get() {
        let _ = io::stdout().flush();
        let mut output = relay.output.lock().expect("command output");
        output.drain();
        output.release_partial_line();
        output.layout.begin_input(input);
    }
}

pub(super) fn print_report(title: Option<&str>, body: &str) -> io::Result<bool> {
    let capture = CAPTURE.lock().expect("command output capture");
    if capture.terminal.is_empty() {
        return Ok(false);
    }
    io::stdout().flush()?;
    let relay = RELAY.get().expect("a started capture has a relay");
    let mut output = relay.output.lock().expect("command output");
    output.drain();
    output.release_partial_line();
    let mut shown = Vec::new();
    output.layout.introduce(&mut shown);
    let introduced = !shown.is_empty();
    let rows = report_text::report_rows(title, body, output.layout.width());
    for row in rows.into_iter().skip(usize::from(introduced)) {
        output.layout.write_row(&row, &mut shown);
    }
    output.display(&shown);
    if let Some(title) = title.filter(|title| body.lines().next() != Some(*title)) {
        output.recorded.extend_from_slice(title.as_bytes());
        output.recorded.push(b'\n');
    }
    output.recorded.extend_from_slice(body.as_bytes());
    output.recorded.push(b'\n');
    Ok(true)
}

pub(super) fn take() -> Option<String> {
    let relay = RELAY.get()?;
    let _ = io::stdout().flush();
    let mut output = relay.output.lock().expect("command output");
    output.drain();
    let recorded = std::mem::take(&mut output.recorded);
    let text = visible_text(&String::from_utf8_lossy(&recorded));
    (!text.is_empty()).then_some(text)
}

pub(crate) fn discard() {
    let _ = take();
}

fn visible_text(recorded: &str) -> String {
    let text = strip_terminal_escapes(recorded);
    let lines: Vec<_> = text
        .split('\n')
        .map(|line| {
            let line = line.trim_end_matches('\r');
            safe_text(line.rsplit('\r').next().unwrap_or(line))
                .trim_end()
                .to_owned()
        })
        .collect();
    lines.join("\n").trim_matches('\n').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relayed_output(terminal: File) -> RelayedOutput {
        let mut layout = ResultLayout::default();
        layout.resize(80, false);
        RelayedOutput {
            source: File::open("/dev/null").unwrap(),
            terminal: Some(terminal),
            carriage_return: false,
            recorded: Vec::new(),
            layout,
        }
    }

    #[test]
    fn relayed_output_restores_the_bytes_written_before_line_ending_translation() {
        let folder = noa_code_tools::tempdir().unwrap();
        let screen = folder.path().join("screen");
        let mut output = relayed_output(File::create(&screen).unwrap());
        for bytes in [&b"one\r\ntwo\r"[..], b"\r\nthree\rfour", b"\r"] {
            output.relay(bytes);
        }
        output.finish();
        let delivered = std::fs::read(screen).unwrap();
        assert_eq!(delivered, b"one\ntwo\r\nthree\rfour\r");
        assert_eq!(output.recorded, delivered);
        assert!(output.terminal.is_none());
    }

    #[test]
    fn recorded_output_keeps_the_final_text_of_each_line_without_controls() {
        assert_eq!(
            visible_text("\x1b[?1049l\x1b[36mSet effort\x1b[0m level to high\r\n"),
            "Set effort level to high"
        );
        assert_eq!(
            visible_text("Copying 1%\rCopying 2%\rCopied\n\n  保存先  a.txt\n\n"),
            "Copied\n\n  保存先  a.txt"
        );
        assert_eq!(visible_text("\x1b[?25h\r\n"), "");
    }
}
