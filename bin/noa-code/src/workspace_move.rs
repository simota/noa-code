use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};
use std::ops::Range;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use noa_code_tools::{ClaudePermissionMode, PermissionRules};
use serde_json::{Map, Value};

use crate::{providers, runtime, tui};

pub const HEADLESS: &str = "/cd isn't available in this environment.";
const F_SETFD: i32 = 2;
pub(crate) const FD_CLOEXEC: i32 = 1;

unsafe extern "C" {
    fn fcntl(fd: i32, command: i32, ...) -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
}

#[derive(Clone)]
pub(crate) struct Handoff {
    fd: i32,
    pid: i32,
}

pub(crate) struct Approval {
    pub(crate) directory: PathBuf,
    pub(crate) extra_body: Option<Map<String, Value>>,
}

impl std::str::FromStr for Handoff {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = "invalid working directory handoff";
        let (fd, pid) = value.split_once(':').ok_or(invalid)?;
        let fd = fd.parse().map_err(|_| invalid)?;
        let pid = pid.parse().map_err(|_| invalid)?;
        if fd < 3 || pid < 1 {
            return Err(invalid);
        }
        Ok(Self { fd, pid })
    }
}

impl Handoff {
    pub(crate) fn receive(self) -> io::Result<Approval> {
        set_descriptor_flags(self.fd, FD_CLOEXEC)?;
        let file = unsafe { std::fs::File::from_raw_fd(self.fd) };
        let mut input = BufReader::new(file);
        let received = read_directory(&mut input).and_then(|directory| {
            let bytes = providers::read_extra_body_bytes(input)?;
            let extra_body = (!bytes.is_empty())
                .then(|| serde_json::from_slice(&bytes).map_err(io::Error::other))
                .transpose()?;
            Ok(Approval {
                directory,
                extra_body,
            })
        });
        let mut status = 0;
        loop {
            if unsafe { waitpid(self.pid, &mut status, 0) } != -1 {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        if status != 0 {
            return Err(io::Error::other("working directory handoff did not finish"));
        }
        received
    }
}

fn read_directory(input: &mut impl BufRead) -> io::Result<PathBuf> {
    let mut line = Vec::new();
    input
        .take(crate::settings::MAX_BYTES as u64)
        .read_until(b'\n', &mut line)?;
    if !line.ends_with(b"\n") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing approved working directory",
        ));
    }
    serde_json::from_slice(&line).map_err(io::Error::other)
}

pub(crate) fn set_descriptor_flags(fd: i32, flags: i32) -> io::Result<()> {
    if unsafe { fcntl(fd, F_SETFD, flags) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn relay() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let directory = read_directory(&mut input)?;
    let bytes = providers::read_extra_body_bytes(input)?;
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &directory)?;
    output.write_all(b"\n")?;
    output.write_all(&bytes)?;
    output.flush()
}

pub(crate) async fn exec(
    mut command: Command,
    directory: &Path,
    extra_body: Option<Map<String, Value>>,
) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(directory)?;
    bytes.push(b'\n');
    if let Some(fields) = extra_body {
        serde_json::to_writer(&mut bytes, &fields)?;
    }
    let (reader, writer) = io::pipe()?;
    let mut relay = crate::process_wrapper::std_command(&std::env::current_exe()?)?
        .arg("workspace-move-relay")
        .stdin(Stdio::piped())
        .stdout(Stdio::from(writer))
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = relay.stdin.take().expect("piped working directory handoff");
    let write = input.write_all(&bytes);
    drop(input);
    let result = if let Err(error) = write {
        Err(error)
    } else {
        command
            .arg("--workspace-move-pipe")
            .arg(format!("{}:{}", reader.as_raw_fd(), relay.id()));
        unsafe {
            command.pre_exec(move || set_descriptor_flags(reader.as_raw_fd(), 0));
        }
        let _stdio = noa_code_tools::mcp::shutdown_stdio().await;
        Err(tui::command_output::replace_process(&mut command))
    };
    drop(command);
    relay.wait()?;
    result
}

pub fn replace_project_instructions(
    system: &str,
    primary: &str,
    cwd: &Path,
) -> (String, Range<usize>) {
    const DIRECTORY: &str = "\n\n<working_directory>";
    const END: &str = "</working_directory>";
    let saved = runtime::without_verification_prompt(system);
    let system = if saved.ends_with(END) {
        saved.rsplit_once(DIRECTORY).map_or(saved, |(base, _)| base)
    } else {
        saved
    };
    let range = noa_code_agent::SystemPromptUpdate::saved_instruction_range(system);
    let refreshed = format!(
        "{}{primary}{}{DIRECTORY}\nThe current working directory is {cwd:?}. Resolve relative paths here.\n{END}",
        &system[..range.start],
        &system[range.end..]
    );
    (refreshed, range.start..range.start + primary.len())
}

pub fn confirm(
    cwd: &Path,
    rules: &PermissionRules,
    argument: &str,
    rich: bool,
) -> io::Result<Option<PathBuf>> {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        println!("{HEADLESS}");
        return Ok(None);
    }
    if argument.is_empty() {
        println!("Use /cd <path>");
        return Ok(None);
    }
    let target = match rules.change_directory_target(cwd, tui::directory_argument(argument)) {
        Ok(target) if target == cwd => {
            println!("Already in {target:?}");
            return Ok(None);
        }
        Ok(target) if target.to_str().is_some() => target,
        Ok(_) => {
            println!("The working directory must have a UTF-8 path.");
            return Ok(None);
        }
        Err(error) => {
            println!("Cannot change directory {argument:?}: {error}");
            return Ok(None);
        }
    };
    eprint!(
        "Trust {target:?} and load its project settings, instructions, skills and MCP configuration? Type yes to confirm: "
    );
    io::stderr().flush()?;
    let reply = if rich {
        tui::read_dialog()?
    } else {
        let mut reply = String::new();
        (crate::tui::read_terminal_line(&io::stdin(), &mut reply)? != 0).then_some(reply)
    };
    if reply.as_deref().map(str::trim) != Some("yes") {
        println!("Directory change cancelled.");
        return Ok(None);
    }
    Ok(Some(target))
}

pub fn command(
    target: &Path,
    saved: Option<(&Path, Option<ClaudePermissionMode>)>,
    options: &[OsString],
    directories: &[PathBuf],
    automatic_storage: bool,
) -> io::Result<Command> {
    let mut command = crate::process_wrapper::std_command(&std::env::current_exe()?)?;
    if !automatic_storage {
        command.arg("repl");
    }
    command
        .arg("--cwd")
        .arg(target)
        .arg("--trust-project-instructions");
    if let Some((transcript, mode)) = saved {
        command
            .arg("--resume")
            .arg(std::path::absolute(transcript)?)
            .arg("--move-session");
        if let Some(mode) = mode {
            command.args(["--permission-mode", mode.name()]);
        }
    }
    let mut options = options.iter();
    while let Some(option) = options.next() {
        if option == "--trust-project-instructions" {
            continue;
        }
        if option == "--permission-mode" && saved.is_some() {
            options.next();
            continue;
        }
        command.arg(option);
    }
    for directory in directories {
        command.arg("--approved-directory").arg(directory);
    }
    Ok(command)
}
