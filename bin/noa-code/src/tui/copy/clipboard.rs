use std::env;
use std::ffi::c_int;
use std::io::{self, PipeWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use noa_code_core::{Image, encode_base64};

const TIMEOUT: Duration = Duration::from_secs(1);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const F_GETFL: c_int = 3;
const F_SETFL: c_int = 4;
#[cfg(target_os = "macos")]
const O_NONBLOCK: c_int = 4;
#[cfg(not(target_os = "macos"))]
const O_NONBLOCK: c_int = 0o4000;

unsafe extern "C" {
    fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
}

pub(in crate::tui) fn send_to_clipboard(
    out: &mut impl Write,
    text: &str,
) -> io::Result<&'static str> {
    let remote = ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .into_iter()
        .any(is_set);
    let tmux = is_set("TMUX");
    if !remote && system_clipboard(text) {
        return Ok(if tmux && send("tmux", &["load-buffer", "-"], text) {
            "the system clipboard and tmux paste buffer"
        } else {
            "the system clipboard"
        });
    }
    if tmux && send("tmux", &["load-buffer", "-w", "-"], text) {
        return Ok("the tmux paste buffer");
    }
    let paste_buffer = tmux && send("tmux", &["load-buffer", "-"], text);
    super::send_osc52(out, text)?;
    Ok(if paste_buffer {
        "the terminal clipboard and tmux paste buffer"
    } else {
        "the terminal clipboard"
    })
}

fn is_set(name: &str) -> bool {
    env::var_os(name).is_some_and(|value| !value.is_empty())
}

#[cfg(target_os = "macos")]
fn system_clipboard(text: &str) -> bool {
    send("pbcopy", &[], text)
}

#[cfg(not(target_os = "macos"))]
fn system_clipboard(text: &str) -> bool {
    const PLAINTEXT: &str = "text/plain;charset=utf-8";
    if (is_set("WSL_INTEROP") || is_set("WSL_DISTRO_NAME"))
        && send(
            "powershell.exe",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$ErrorActionPreference = 'Stop'; $reader = [System.IO.StreamReader]::new([Console]::OpenStandardInput(), [System.Text.UTF8Encoding]::new($false)); Set-Clipboard -Value ($reader.ReadToEnd())",
            ],
            text,
        )
    {
        return true;
    }
    if is_set("WAYLAND_DISPLAY") && send("wl-copy", &["--type", PLAINTEXT], text) {
        send("wl-copy", &["--primary", "--type", PLAINTEXT], text);
        return true;
    }
    if !is_set("DISPLAY") {
        return false;
    }
    if send("xclip", &["-in", "-selection", "clipboard"], text) {
        send("xclip", &["-in", "-selection", "primary"], text);
        return true;
    }
    if send("xsel", &["--input", "--clipboard"], text) {
        send("xsel", &["--input", "--primary"], text);
        return true;
    }
    false
}

fn executable(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(name))
        .find(|file| {
            file.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

pub(in crate::tui) fn read_image() -> Option<Image> {
    let bytes = system_image(Instant::now() + TIMEOUT)?;
    let media_type = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        return None;
    };
    Image::from_base64(media_type, &encode_base64(&bytes))
}

const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

#[cfg(target_os = "macos")]
fn system_image(deadline: Instant) -> Option<Vec<u8>> {
    let data = capture(
        "osascript",
        &["-e", "return the clipboard as «class PNGf»"],
        2 * MAX_IMAGE_BYTES + 14,
        deadline,
    );
    let Some(data) = data else {
        return capture("pngpaste", &["-"], MAX_IMAGE_BYTES, deadline);
    };
    let hex = std::str::from_utf8(&data)
        .ok()?
        .trim()
        .strip_prefix("«data PNGf")?
        .strip_suffix('»')?;
    if !hex.len().is_multiple_of(2) || !hex.is_ascii() {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|start| u8::from_str_radix(&hex[start..start + 2], 16).ok())
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn system_image(deadline: Instant) -> Option<Vec<u8>> {
    if (is_set("WSL_INTEROP") || is_set("WSL_DISTRO_NAME"))
        && let Some(bytes) = capture(
            "powershell.exe",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-Command",
                "$ErrorActionPreference = 'Stop'; Add-Type -AssemblyName System.Windows.Forms; $image = [System.Windows.Forms.Clipboard]::GetImage(); if (!$image) { exit 1 }; $png = [System.IO.MemoryStream]::new(); $image.Save($png, [System.Drawing.Imaging.ImageFormat]::Png); $png.WriteTo([Console]::OpenStandardOutput())",
            ],
            MAX_IMAGE_BYTES,
            deadline,
        )
    {
        return Some(bytes);
    }
    for mime in ["image/png", "image/jpeg", "image/gif", "image/webp"] {
        if is_set("WAYLAND_DISPLAY")
            && let Some(bytes) = capture(
                "wl-paste",
                &["--no-newline", "--type", mime],
                MAX_IMAGE_BYTES,
                deadline,
            )
        {
            return Some(bytes);
        }
        if is_set("DISPLAY")
            && let Some(bytes) = capture(
                "xclip",
                &["-out", "-selection", "clipboard", "-target", mime],
                MAX_IMAGE_BYTES,
                deadline,
            )
        {
            return Some(bytes);
        }
    }
    None
}

fn capture(program: &str, args: &[&str], limit: usize, deadline: Instant) -> Option<Vec<u8>> {
    if Instant::now() >= deadline {
        return None;
    }
    let mut child = Command::new(executable(program)?)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take().expect("clipboard stdout");
    let fd = stdout.as_raw_fd();
    let flags = unsafe { fcntl(fd, F_GETFL) };
    let mut data = Vec::new();
    if flags != -1 && unsafe { fcntl(fd, F_SETFL, flags | O_NONBLOCK) } != -1 {
        let mut eof = false;
        while Instant::now() < deadline {
            if !eof {
                match (&mut stdout)
                    .take((limit + 1 - data.len()) as u64)
                    .read_to_end(&mut data)
                {
                    Ok(_) if data.len() > limit => break,
                    Ok(_) => eof = true,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => break,
                }
            }
            match child.try_wait() {
                Ok(Some(status)) if !status.success() => return None,
                Ok(Some(_)) if eof => return (!data.is_empty()).then_some(data),
                Ok(_) => std::thread::sleep(POLL_INTERVAL),
                Err(_) => break,
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

fn send(program: &str, args: &[&str], text: &str) -> bool {
    let Some(program) = executable(program) else {
        return false;
    };
    let Ok((reader, mut input)) = io::pipe() else {
        return false;
    };
    let fd = input.as_raw_fd();
    let flags = unsafe { fcntl(fd, F_GETFL) };
    if flags == -1 || unsafe { fcntl(fd, F_SETFL, flags | O_NONBLOCK) } == -1 {
        return false;
    }
    let deadline = Instant::now() + TIMEOUT;
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(reader)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let written = write_before(&mut input, text.as_bytes(), deadline);
    drop(input);
    while written && Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

fn write_before(input: &mut PipeWriter, mut bytes: &[u8], deadline: Instant) -> bool {
    while !bytes.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        match input.write(bytes) {
            Ok(0) => return false,
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(remaining.min(POLL_INTERVAL));
            }
            Err(_) => return false,
        }
    }
    true
}
