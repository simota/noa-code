use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) fn noa_code_on_terminal(
    server: &FakeAnthropic,
    args: &[&str],
    stdin: &str,
    result: Option<&Path>,
    state: Option<&Path>,
) -> Output {
    let mut command = noa_code_command(Some(server), result);
    if let Some(state) = state {
        command.env("XDG_STATE_HOME", state);
    }
    run_on_terminal(command, args, stdin)
}

pub(crate) fn run_on_terminal(command: Command, args: &[&str], stdin: &str) -> Output {
    let input = stdin.to_owned();
    let mut commands = input
        .lines()
        .map(ToOwned::to_owned)
        .collect::<VecDeque<_>>();
    drive_terminal(command, args, false, move |text| {
        if let Some(end) = [
            "Type yes to approve: ",
            "MCP configuration? Type yes to confirm: ",
        ]
        .iter()
        .find_map(|prompt| terminal_prompt(text, prompt))
        {
            return Some((end, "yes\n".into()));
        }
        let end = [
            "noa-code> ",
            "Choose a session number (Enter cancels): ",
            "Choose a plugin menu number (Enter cancels): ",
            "Plugin option value (Enter keeps current): ",
        ]
        .iter()
        .find_map(|prompt| terminal_prompt(text, prompt))?;
        let line = commands.pop_front().unwrap_or_else(|| "/exit".into());
        Some((end, format!("{line}\n")))
    })
}

pub(crate) fn without_sgr(screen: &str) -> String {
    let mut visible = String::with_capacity(screen.len());
    let mut rest = screen;
    while let Some(start) = rest.find("\x1b[") {
        visible.push_str(&rest[..start]);
        let tail = &rest[start + 2..];
        let length = tail
            .find(|ch: char| !ch.is_ascii_digit() && ch != ';')
            .unwrap_or(tail.len());
        if tail[length..].starts_with('m') {
            rest = &tail[length + 1..];
        } else {
            visible.push_str("\x1b[");
            rest = tail;
        }
    }
    visible.push_str(rest);
    visible
}

pub(crate) fn without_session_time(session: &[u8]) -> Vec<&[u8]> {
    session
        .split_inclusive(|byte| *byte == b'\n')
        .filter(|line| !line.starts_with(b"{\"session_duration_ms\":"))
        .collect()
}

pub(crate) fn terminal_prompt(output: &[u8], prompt: &str) -> Option<usize> {
    if without_sgr(prompt) != prompt {
        return output
            .windows(prompt.len())
            .position(|window| window == prompt.as_bytes())
            .map(|start| start + prompt.len());
    }
    let mut visible = Vec::with_capacity(output.len());
    let mut ends = Vec::with_capacity(output.len());
    let mut index = 0;
    let match_row_end = prompt.contains("\r\n") && !prompt.contains("\x1b[K");
    while index < output.len() {
        if match_row_end && output[index..].starts_with(b"\x1b[K\r\n") {
            index += 3;
            continue;
        }
        if output[index] == 0x1b
            && output.get(index + 1) == Some(&b'[')
            && let Some(length) = output[index + 2..]
                .iter()
                .position(|byte| !matches!(byte, b'0'..=b'9' | b';'))
            && output[index + 2 + length] == b'm'
        {
            index += length + 3;
            continue;
        }
        visible.push(output[index]);
        index += 1;
        ends.push(index);
    }
    visible
        .windows(prompt.len())
        .position(|window| window == prompt.as_bytes())
        .map(|start| ends[start + prompt.len() - 1])
}

pub(crate) fn terminal_sequence(command: Command, args: &[&str], steps: &[(&str, &str)]) -> Output {
    terminal_sequence_with_stdout(command, args, steps, false)
}

pub(crate) fn terminal_sequence_with_stdout(
    command: Command,
    args: &[&str],
    steps: &[(&str, &str)],
    stdout_terminal: bool,
) -> Output {
    let mut steps: VecDeque<_> = steps
        .iter()
        .map(|(prompt, response)| (prompt.to_string(), response.to_string()))
        .collect();
    drive_terminal(command, args, stdout_terminal, move |text| {
        let mut consumed = 0;
        while let Some(end) = steps
            .front()
            .and_then(|(prompt, _)| terminal_prompt(&text[consumed..], prompt))
        {
            consumed += end;
            let (_, response) = steps.pop_front().unwrap();
            if !response.is_empty() {
                return Some((consumed, response));
            }
        }
        (consumed != 0).then_some((consumed, String::new()))
    })
}

pub(crate) fn drive_terminal(
    mut command: Command,
    args: &[&str],
    stdout_terminal: bool,
    mut respond: impl FnMut(&[u8]) -> Option<(usize, String)> + Send + 'static,
) -> Output {
    let fresh_config = command
        .get_envs()
        .any(|(name, value)| {
            name == "CLAUDE_CONFIG_DIR" && value.is_some_and(|path| path == "/dev/null")
        })
        .then(Workspace::new);
    if let Some(config) = &fresh_config {
        command.env("CLAUDE_CONFIG_DIR", &config.0);
    }
    let mut confirmed_menu = false;
    drive_terminal_with_input(command, args, stdout_terminal, move |text| {
        if let Some(answer) = respond(text) {
            confirmed_menu = false;
            return Some(answer);
        }
        if let Some(end) = terminal_prompt(text, "Trust this workspace? [y/N] ") {
            return Some((end, "y\n".into()));
        }
        if !confirmed_menu && let Some(end) = terminal_prompt(text, "Trust this workspace") {
            confirmed_menu = true;
            return Some((end, "\x1b[B\r".into()));
        }
        None
    })
}

pub(crate) fn drive_terminal_with_input(
    command: Command,
    args: &[&str],
    stdout_terminal: bool,
    respond: impl FnMut(&[u8]) -> Option<(usize, String)> + Send + 'static,
) -> Output {
    drive_terminal_with_input_for(
        command,
        args,
        stdout_terminal,
        Duration::from_secs(15),
        respond,
    )
}

fn type_keys(terminal: &mut std::fs::File, keys: &str) -> std::io::Result<()> {
    const EIO: i32 = 5;

    if !keys.ends_with('\n') {
        wait_for_key_input(terminal);
    }
    match terminal.write_all(keys.as_bytes()) {
        Err(error) if error.raw_os_error() == Some(EIO) => Ok(()),
        written => written,
    }
}

fn wait_for_key_input(terminal: &std::fs::File) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while reads_whole_lines(terminal) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn reads_whole_lines(terminal: &std::fs::File) -> bool {
    use std::ffi::c_int;

    #[cfg(target_os = "macos")]
    type Flags = u64;
    #[cfg(not(target_os = "macos"))]
    type Flags = u32;
    const ICANON: Flags = if cfg!(target_os = "macos") {
        0x100
    } else {
        0x2
    };

    #[repr(C, align(8))]
    struct Attributes {
        input: Flags,
        output: Flags,
        control: Flags,
        local: Flags,
        rest: [u8; 128],
    }
    unsafe extern "C" {
        fn tcgetattr(fd: c_int, attributes: *mut Attributes) -> c_int;
    }

    let mut attributes = Attributes {
        input: 0,
        output: 0,
        control: 0,
        local: 0,
        rest: [0; 128],
    };
    let read = unsafe { tcgetattr(terminal.as_raw_fd(), &mut attributes) };
    read == 0 && attributes.local & ICANON != 0
}

pub(crate) fn drive_terminal_with_input_for(
    mut command: Command,
    args: &[&str],
    stdout_terminal: bool,
    timeout: Duration,
    mut respond: impl FnMut(&[u8]) -> Option<(usize, String)> + Send + 'static,
) -> Output {
    use std::ffi::{CStr, OsStr, c_char, c_int};
    use std::fs::File;
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn grantpt(fd: c_int) -> c_int;
        fn unlockpt(fd: c_int) -> c_int;
        fn ptsname(fd: c_int) -> *const c_char;
    }

    let terminal = || File::options().read(true).write(true).to_owned();
    let mut master = terminal().open("/dev/ptmx").unwrap();
    let fd = master.as_raw_fd();
    assert_eq!(unsafe { grantpt(fd) }, 0);
    assert_eq!(unsafe { unlockpt(fd) }, 0);
    let slave = {
        static TERMINAL_NAME: Mutex<()> = Mutex::new(());
        let _guard = TERMINAL_NAME.lock().unwrap();
        let path = unsafe { ptsname(fd) };
        assert!(!path.is_null());
        let path = OsStr::from_bytes(unsafe { CStr::from_ptr(path) }.to_bytes());
        terminal().open(path).unwrap()
    };
    if let Some(columns) = command.get_envs().find_map(|(name, value)| {
        (name == "NOA_TEST_TERMINAL_COLUMNS")
            .then_some(value)
            .flatten()
            .map(ToOwned::to_owned)
    }) {
        let status = Command::new("stty")
            .args(["rows", "24", "cols"])
            .arg(columns)
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .status()
            .unwrap();
        assert!(status.success());
        command.env_remove("NOA_TEST_TERMINAL_COLUMNS");
    }
    let stdout = if stdout_terminal {
        Stdio::from(slave.try_clone().unwrap())
    } else {
        Stdio::piped()
    };
    let mut child = command
        .args(args)
        .stdin(slave.try_clone().unwrap())
        .stderr(slave)
        .stdout(stdout)
        .spawn()
        .unwrap();
    drop(command);
    let terminal = std::thread::spawn(move || {
        let mut typing: Option<std::thread::JoinHandle<std::io::Result<()>>> = None;
        let mut output = Vec::new();
        let mut handled = 0;
        let mut bytes = [0; 4096];
        while let Ok(count) = master.read(&mut bytes) {
            if count == 0 {
                break;
            }
            output.extend_from_slice(&bytes[..count]);
            if let Some((consumed, response)) = respond(&output[handled..]) {
                if let Some(writing) = typing.take() {
                    writing.join().unwrap().unwrap();
                }
                if !response.is_empty() {
                    let mut writer = master.try_clone().unwrap();
                    typing = Some(std::thread::spawn(move || {
                        type_keys(&mut writer, &response)
                    }));
                }
                handled += consumed;
            }
        }
        if let Some(writing) = typing {
            writing.join().unwrap().unwrap();
        }
        output
    });
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            timed_out = true;
            child.kill().unwrap();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut output = child.wait_with_output().unwrap();
    output.stderr = terminal.join().unwrap();
    assert!(
        !timed_out,
        "terminal fixture timed out: {}",
        text(&output).1
    );
    output
}

#[test]
fn keys_wait_until_a_terminal_that_shows_its_prompt_early_reads_them_singly() {
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "printf 'ready> '; sleep 0.3; stty raw; dd bs=1 count=1 2>/dev/null | od -An -tx1; stty sane",
    ]);
    let output = terminal_sequence_with_stdout(command, &[], &[("ready> ", "\r")], true);
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("0d"), "{screen}");
    assert!(!screen.contains("0a"), "{screen}");
}
