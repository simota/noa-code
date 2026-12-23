use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use noa_code_core::ToolOutput;

use super::grep::{GrepInput, OutputMode, grep_line, grep_output};
use super::page::SearchPage;
use super::search_timeout_error;

pub(super) fn supports_query(input: &GrepInput) -> bool {
    let requires_line_regex = !input.multiline
        && (input.pattern.contains(['\n', '\r'])
            || [r"\r", r"\n", r"\z"]
                .iter()
                .any(|escape| input.pattern.contains(escape)));
    let requires_path_filter = input.glob.as_deref().is_some_and(|glob| {
        !glob.starts_with('!')
            && (input.file_type.is_some() || glob.contains(['/', ':']) || glob.is_empty())
    });
    !requires_line_regex && !requires_path_filter
}

pub(super) fn grep_with_system_rg(
    input: &GrepInput,
    root: &Path,
    cwd: &Path,
    program: &Path,
    timeout: Duration,
) -> ToolOutput {
    let started = Instant::now();
    let mut command = rg_command(input, root, program);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return ToolOutput::error(format!(
                "system ripgrep ({}) failed to start: {error}",
                program.display()
            ));
        }
    };
    let stdout_pipe = child.stdout.take().expect("piped rg stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped rg stderr");
    let cwd = cwd.to_owned();
    let mode = input.output_mode;
    let numbers = input.line_numbers.unwrap_or(true);
    let page = SearchPage::new(input.offset, input.head_limit);
    let stdout_thread = std::thread::spawn(move || {
        collect_output(BufReader::new(stdout_pipe), &cwd, mode, numbers, page)
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        (&mut stderr_pipe)
            .take(super::GREP_MAX_CHARS as u64)
            .read_to_end(&mut bytes)?;
        io::copy(&mut stderr_pipe, &mut io::sink())?;
        Ok::<_, io::Error>(bytes)
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return search_timeout_error("grep", timeout);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return ToolOutput::error(format!("system ripgrep failed: {error}")),
        }
    };
    let result = stdout_thread.join();
    let Ok(Ok(stderr_bytes)) = stderr_thread.join() else {
        return ToolOutput::error("system ripgrep failed to read diagnostics");
    };
    if !status.success() && status.code() != Some(1) {
        let err = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
        return ToolOutput::error(if err.is_empty() {
            format!("system ripgrep exited with {status}")
        } else {
            err
        });
    }
    let Ok(Ok(results)) = result else {
        return ToolOutput::error("system ripgrep failed to read search results");
    };
    grep_output(
        input,
        &results.page,
        results.filenames,
        results.files,
        results.matches,
    )
}

struct Results {
    page: SearchPage,
    filenames: Vec<String>,
    files: usize,
    matches: usize,
}

fn collect_output(
    stdout: impl BufRead,
    cwd: &Path,
    mode: OutputMode,
    numbers: bool,
    mut page: SearchPage,
) -> io::Result<Results> {
    let mut files = 0;
    let mut matches = 0;
    let prefix = format!("{}/", cwd.to_string_lossy().trim_end_matches('/'));
    for bytes in stdout.split(b'\n') {
        let bytes = bytes?;
        let Ok(raw) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let raw = raw.strip_prefix(&prefix).unwrap_or(raw);
        let entry = raw.strip_prefix("./").unwrap_or(raw);
        if entry.is_empty() {
            continue;
        }
        match mode {
            OutputMode::FilesWithMatches => {
                page.push(|| entry.to_owned());
            }
            OutputMode::Count => {
                if let Some((_, count)) = entry.rsplit_once(':')
                    && let Ok(found) = count.parse::<usize>()
                    && found > 0
                {
                    files += 1;
                    matches += found;
                    page.push(|| entry.to_owned());
                }
            }
            OutputMode::Content => {
                page.push(|| content_line(entry, numbers));
            }
        }
    }
    let filenames = if matches!(mode, OutputMode::FilesWithMatches) {
        page.content.clone()
    } else {
        Vec::new()
    };
    Ok(Results {
        page,
        filenames,
        files,
        matches,
    })
}

fn content_line(entry: &str, numbers: bool) -> String {
    if let Some((path, rest)) = entry.split_once('\0')
        && let Some(index) = rest.find([':', '-'])
        && let Ok(line) = rest[..index].parse::<usize>()
    {
        return grep_line(
            path,
            numbers.then_some(line),
            rest.as_bytes()[index] == b':',
            &rest[index + 1..],
        );
    }
    entry.to_owned()
}

fn rg_command(input: &GrepInput, root: &Path, program: &Path) -> Command {
    let mut command = Command::new(program);
    command.args([
        "--no-config",
        "--color=never",
        "--no-heading",
        "--with-filename",
        "--sort",
        "path",
    ]);
    if !input.multiline {
        command.arg("--crlf");
    }
    match input.output_mode {
        OutputMode::FilesWithMatches => {
            command.arg("--files-with-matches");
        }
        OutputMode::Count => {
            command.arg("--count");
        }
        OutputMode::Content => {
            command.args(["--line-number", "--null"]);
            if input.only_matching {
                command.arg("--only-matching");
            }
            let (before, after) = input.context();
            if before > 0 {
                command.arg("-B").arg(before.to_string());
            }
            if after > 0 {
                command.arg("-A").arg(after.to_string());
            }
        }
    }
    if input.case_insensitive {
        command.arg("--ignore-case");
    }
    if input.multiline {
        command.args(["--multiline", "--multiline-dotall"]);
    }
    if let Some(glob) = &input.glob {
        if glob.starts_with('!') {
            command.arg("--glob").arg(glob);
        } else {
            command
                .arg("--type-add")
                .arg(format!("noagrep:{glob}"))
                .args(["--type", "noagrep"]);
        }
    }
    if let Some(file_type) = &input.file_type {
        command.arg("--type").arg(file_type);
    }
    command
        .arg("--")
        .arg(&input.pattern)
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}
