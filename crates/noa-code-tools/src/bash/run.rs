use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::{self, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use noa_code_core::ToolOutput;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::net::unix::pipe::Sender;

use super::process::BashLaunch;
use super::{BashProcess, ChildGroup, keep_tail, read_stream_tail};
use crate::{PermissionMode, ProtectedPaths, cgroup, hooks, sandbox, subprocess};

pub(super) async fn run_bash(
    script: &str,
    timeout: Duration,
    mode: PermissionMode,
    protected: &ProtectedPaths,
    directories: &[PathBuf],
    launch: &mut BashLaunch<'_>,
) -> ToolOutput {
    launch.observed = None;
    launch.viewed_text = false;
    if let Some(runner) = hooks::background_bash_runner()
        && (runner.supports_git_trace() || hooks::git_ref_trace().is_none())
    {
        return match BashProcess::prepare(script, timeout, mode, protected, directories, launch) {
            Ok(process) => {
                let shell_output = hooks::shell_output();
                let _activity = hooks::record_bash_activity(shell_output.as_ref());
                let result = runner.run(process, shell_output).await;
                launch.observed = result.directory;
                launch.viewed_text = result.viewed_text;
                result.output
            }
            Err(error) => ToolOutput::error(format!("Cannot prepare Bash process: {error}")),
        };
    }
    run_bash_local(script, timeout, mode, protected, directories, launch).await
}

pub(super) async fn run_bash_local(
    script: &str,
    timeout: Duration,
    mode: PermissionMode,
    protected: &ProtectedPaths,
    directories: &[PathBuf],
    launch: &mut BashLaunch<'_>,
) -> ToolOutput {
    let mut command = match sandbox::bash(
        mode,
        launch.workspace,
        directories,
        protected,
        &launch.policy,
        launch.shell.as_deref(),
    ) {
        Ok(command) => command,
        Err(e) => return ToolOutput::error(format!("cannot configure sandbox: {e}")),
    };
    if mode != PermissionMode::Full
        && let Some(tmpdir) = noa_code_core::sandbox_temp_dir_for(
            noa_code_core::effective_internal_temp_root().as_deref(),
        )
    {
        command.env("TMPDIR", tmpdir);
    }
    let (script, stdin, startup_pipe) = match bash_input(script, launch.startup) {
        Ok(input) => input,
        Err(error) => {
            return ToolOutput::error(format!("cannot prepare Bash environment: {error}"));
        }
    };
    let (script, report) = match bash_directory_report(&mut command, script, launch.track_directory)
    {
        Ok(report) => report,
        Err(error) => {
            return ToolOutput::error(format!("cannot track the Bash working directory: {error}"));
        }
    };
    let script = apply_git_ref_trace(&mut command, script);
    let script = match &launch.shell_prefix {
        Some(prefix) => Cow::Owned(subprocess::wrap_shell_command(prefix, script.as_ref())),
        None => script,
    };
    apply_launch_environment(&mut command, launch);
    let child = command
        .arg("-c")
        .arg(script.as_ref())
        .current_dir(launch.cwd)
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_CHILD_SESSION", "1")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("CLAUDE_CODE_SESSION_ACCESS_TOKEN")
        .env_remove("AWS_BEARER_TOKEN_BEDROCK")
        .env_remove("ANTHROPIC_AWS_API_KEY")
        .env_remove("ANTHROPIC_IDENTITY_TOKEN")
        .env_remove("ANTHROPIC_IDENTITY_TOKEN_FILE")
        .env_remove("OPENAI_API_KEY")
        .env_remove("TYPESAFE_API_KEY")
        .env_remove("BASH_ENV")
        .env_remove("ENV")
        .env_remove(hooks::SHELL_ENV_FILE)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return ToolOutput::error(format!("spawn failed: {e}")),
    };
    cgroup::attach_pid(child.id(), cgroup::ProcessKind::Tool, false);
    let mut group = ChildGroup(child.id().map(|pid| pid as i32));
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (mut stdout_tail, mut stderr_tail) = (VecDeque::new(), VecDeque::new());
    let startup = launch.startup;
    let shell_output = hooks::shell_output();
    let _activity = hooks::record_bash_activity(shell_output.as_ref());
    let separate_streams = shell_output
        .as_ref()
        .is_some_and(hooks::ShellOutput::separate_streams);
    let initialize = async move {
        if let Some(mut pipe) = startup_pipe {
            match pipe.write_all(startup).await {
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
                result => result,
            }
        } else {
            Ok(())
        }
    };
    let max_output_chars = launch.max_output_chars;
    let output = async {
        tokio::try_join!(
            child.wait(),
            read_stream_tail(
                stdout,
                &mut stdout_tail,
                shell_output.as_ref(),
                max_output_chars
            ),
            read_stream_tail(
                stderr,
                &mut stderr_tail,
                shell_output
                    .as_ref()
                    .filter(|output| output.writes_stderr()),
                max_output_chars,
            ),
            initialize,
        )
    };
    let finished = {
        let mut output = std::pin::pin!(output);
        let result = tokio::time::timeout(timeout, &mut output).await;
        if result.is_err()
            && let Some(hooks) = &shell_output
            && hooks.continue_after_timeout().await
        {
            tokio::task::yield_now().await;
            Ok(output.await)
        } else {
            result
        }
    };
    let stdout = String::from_utf8_lossy(stdout_tail.make_contiguous());
    let stderr = String::from_utf8_lossy(stderr_tail.make_contiguous());
    let status = match finished {
        Ok(Ok((status, (), (), ()))) => {
            group.0 = None;
            status
        }
        Ok(Err(e)) => return ToolOutput::error(format!("wait failed: {e}")),
        Err(_) => {
            return timed_out_output(
                timeout,
                &stdout,
                &stderr,
                separate_streams,
                max_output_chars,
            );
        }
    };
    if let Some(report) = report {
        match read_bash_directory(report) {
            Ok(path) => launch.observed = path,
            Err(error) => {
                return ToolOutput::error(format!(
                    "cannot read the Bash working directory: {error}"
                ));
            }
        }
    }
    launch.viewed_text = status.success()
        && launch.view.is_some_and(|view| view.printed_text(&stdout))
        && (separate_streams || stderr.chars().take(max_output_chars).count() < max_output_chars);
    finished_output(status, &stdout, &stderr, separate_streams, max_output_chars)
}

fn apply_git_ref_trace<'a>(
    command: &mut tokio::process::Command,
    script: Cow<'a, str>,
) -> Cow<'a, str> {
    if let Some((writer, trace_push)) = hooks::git_ref_trace() {
        let fd = inherit_bash_fd(command, writer);
        #[cfg(target_os = "macos")]
        {
            let mut names = vec!["GIT_TRACE_REFS"];
            if trace_push {
                names.push("GIT_TRACE_PACKET");
                if std::env::var_os("GIT_TRACE2_EVENT").is_none() {
                    names.push("GIT_TRACE2_EVENT");
                }
            }
            let branches = (4..=9)
                .rev()
                .map(|slot| {
                    let exports = names
                        .iter()
                        .map(|name| format!("{name}={slot}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("[[ ! -e /dev/fd/{slot} ]] && exec {slot}>&{fd}; then export {exports}")
                })
                .collect::<Vec<_>>()
                .join("\nelif ");
            return Cow::Owned(format!("if {branches}\nfi\n{script}"));
        }
        #[cfg(not(target_os = "macos"))]
        {
            let target = format!("/dev/fd/{fd}");
            command.env("GIT_TRACE_REFS", &target);
            if trace_push {
                command.env("GIT_TRACE_PACKET", &target);
                if std::env::var_os("GIT_TRACE2_EVENT").is_none() {
                    command.env("GIT_TRACE2_EVENT", &target);
                }
            }
        }
    }
    script
}

fn apply_launch_environment(command: &mut tokio::process::Command, launch: &BashLaunch<'_>) {
    command.process_group(0);
    if launch.env_scrub {
        subprocess::apply_env_scrub(command);
    }
    hooks::strip_otel_env(command);
    command.envs(launch.environment.iter().cloned());
    hooks::apply_trace_context(command);
    launch.peer_socket.apply(command);
    if let Some(session_id) = launch.session_id.filter(|id| !id.is_empty()) {
        command.env("CLAUDE_CODE_SESSION_ID", session_id);
    }
    if launch.claude_pid != 0 {
        command.env("CLAUDE_PID", launch.claude_pid.to_string());
    }
}

fn timed_out_output(
    timeout: Duration,
    stdout: &str,
    stderr: &str,
    separate_streams: bool,
    max_output_chars: usize,
) -> ToolOutput {
    let reason = format!("timed out after {}s and was killed", timeout.as_secs());
    if separate_streams {
        return ToolOutput::error(reason).with_response(json!({
            "stdout": keep_tail(stdout, max_output_chars),
            "stderr": keep_tail(stderr, max_output_chars),
        }));
    }
    let streams = format!("{stdout}{stderr}");
    let streams = keep_tail(&streams, max_output_chars);
    let separator = if streams.is_empty() { "" } else { "\n" };
    ToolOutput::error(format!("{reason}{separator}{streams}"))
}

fn finished_output(
    status: std::process::ExitStatus,
    stdout: &str,
    stderr: &str,
    separate_streams: bool,
    max_output_chars: usize,
) -> ToolOutput {
    let code = status
        .code()
        .map_or_else(|| "killed by signal".to_string(), |c| c.to_string());
    let streams = keep_tail(&format!("{stdout}{stderr}"), max_output_chars);
    let text = format!("exit: {code}\n{streams}");
    if separate_streams {
        let output = if status.success() {
            ToolOutput::ok(text)
        } else {
            ToolOutput::error(text)
        };
        output.with_response(json!({
            "stdout": keep_tail(stdout, max_output_chars),
            "stderr": keep_tail(stderr, max_output_chars),
            "exitCode": status.code(),
        }))
    } else if status.success() {
        ToolOutput::ok(text).with_response(json!({
            "stdout":streams,"stderr":"","interrupted":false,"isImage":false
        }))
    } else {
        ToolOutput::error(text)
    }
}

fn bash_directory_report<'a>(
    command: &mut tokio::process::Command,
    script: Cow<'a, str>,
    track: bool,
) -> io::Result<(Cow<'a, str>, Option<std::fs::File>)> {
    if !track {
        return Ok((script, None));
    }
    let file = tempfile::tempfile_in(noa_code_core::internal_temp_dir())?;
    let fd = inherit_bash_fd(command, file.try_clone()?);
    let script = format!("trap 'builtin pwd -P >&{fd}' EXIT\n{script}");
    Ok((Cow::Owned(script), Some(file)))
}

fn inherit_bash_fd(
    command: &mut tokio::process::Command,
    writer: impl AsRawFd + Send + Sync + 'static,
) -> std::os::fd::RawFd {
    let fd = writer.as_raw_fd();
    unsafe {
        command.pre_exec(move || {
            unsafe extern "C" {
                fn fcntl(fd: i32, op: i32, ...) -> i32;
            }
            const F_SETFD: i32 = 2;
            if fcntl(writer.as_raw_fd(), F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    fd
}

fn read_bash_directory(mut report: std::fs::File) -> io::Result<Option<PathBuf>> {
    use std::io::Read;

    report.rewind()?;
    let mut bytes = Vec::new();
    report.take(65_536).read_to_end(&mut bytes)?;
    Ok(bytes
        .strip_suffix(b"\n")
        .map(|path| PathBuf::from(std::ffi::OsStr::from_bytes(path)))
        .filter(|path| path.is_absolute()))
}

fn bash_input<'a>(
    script: &'a str,
    startup: &[u8],
) -> io::Result<(Cow<'a, str>, Stdio, Option<Sender>)> {
    if startup.is_empty() {
        return Ok((Cow::Borrowed(script), Stdio::null(), None));
    }
    let (input, writer) = io::pipe()?;
    let writer = Sender::from_owned_fd(writer.into())?;
    let script = format!("exec 3<&0 </dev/null\n. /dev/fd/3\nexec 3<&-\n{script}");
    Ok((Cow::Owned(script), Stdio::from(input), Some(writer)))
}

pub(super) fn bash_with_plugin_path<'a>(command: &'a str, paths: &[PathBuf]) -> Cow<'a, str> {
    let mut suffix = String::new();
    for path in paths {
        if !suffix.is_empty() {
            suffix.push(':');
        }
        for &byte in path.as_os_str().as_bytes() {
            if byte.is_ascii() && !byte.is_ascii_control() && !matches!(byte, b'\'' | b'\\') {
                suffix.push(char::from(byte));
            } else {
                write!(suffix, "\\x{byte:02x}").expect("writing to a string");
            }
        }
    }
    if suffix.is_empty() {
        Cow::Borrowed(command)
    } else {
        Cow::Owned(format!(
            "builtin export PATH=\"${{PATH+$PATH:}}\"$'{suffix}'\n{command}"
        ))
    }
}
