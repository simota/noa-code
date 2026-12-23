use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use noa_code_core::file_lock::FileLock;
#[cfg(target_os = "linux")]
const UNIT: &str = "noa-code-daemon.service";
#[cfg(target_os = "macos")]
const LABEL: &str = "com.noa-code.daemon";

pub(super) fn uninstall() -> io::Result<()> {
    let home = std::env::home_dir().ok_or_else(|| io::Error::other("No home directory."))?;
    #[cfg(target_os = "linux")]
    let path = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|directory| Path::new(directory).is_absolute())
        .map_or_else(|| home.join(".config"), std::path::PathBuf::from)
        .join("systemd/user")
        .join(UNIT);
    #[cfg(target_os = "macos")]
    let path = home
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"));
    match File::open(path.parent().expect("service registration directory")) {
        Ok(directory) => {
            let _directory = FileLock::exclusive(directory)?;
            if let Some(metadata) = registration(&path)? {
                remove(&path, &metadata)?;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    println!("uninstalled");
    Ok(())
}

fn registration(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() || metadata.is_symlink() => Ok(Some(metadata)),
        Ok(_) => Err(io::Error::other("Expected a supervisor service file.")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn still_registered(path: &Path, expected: &fs::Metadata) -> io::Result<bool> {
    let Some(current) = registration(path)? else {
        return Ok(false);
    };
    if (current.dev(), current.ino()) != (expected.dev(), expected.ino()) {
        return Err(io::Error::other(
            "The supervisor service file changed during uninstall.",
        ));
    }
    Ok(true)
}

fn request(manager: &str, arguments: &[&str]) -> io::Result<Output> {
    Command::new(manager)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
}

fn check(operation: &str, output: Output) -> io::Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let diagnostic = crate::tui::safe_text(String::from_utf8_lossy(&output.stderr).trim());
    Err(io::Error::other(format!(
        "{operation} failed ({}). {diagnostic}",
        output.status
    )))
}

#[cfg(target_os = "linux")]
fn remove(path: &Path, expected: &fs::Metadata) -> io::Result<()> {
    let manager = "systemctl";
    check(
        "Disabling the supervisor service",
        request(manager, &["--user", "disable", "--now", UNIT])?,
    )?;
    if !still_registered(path, expected)? {
        return Ok(());
    }
    let pending = path.with_file_name(format!(
        ".{UNIT}.{}",
        crate::managed_sessions::random_session_id()?
    ));
    fs::rename(path, &pending)?;
    let reload = request(manager, &["--user", "daemon-reload"])
        .and_then(|output| check("Reloading user services", output));
    if let Err(error) = reload {
        if let Err(restore) = fs::hard_link(&pending, path) {
            return Err(io::Error::other(format!(
                "{error} Could not restore service file from {}: {restore}",
                crate::tui::safe_text(&pending.to_string_lossy())
            )));
        }
        fs::remove_file(pending)?;
        return Err(error);
    }
    fs::remove_file(pending)
}

#[cfg(target_os = "macos")]
fn remove(path: &Path, expected: &fs::Metadata) -> io::Result<()> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    let target = format!("gui/{}/{LABEL}", unsafe { geteuid() });
    let status = request("launchctl", &["print", &target])?;
    if status.status.success() {
        check(
            "Unloading the supervisor service",
            request("launchctl", &["bootout", &target])?,
        )?;
    } else if !String::from_utf8_lossy(&status.stderr).contains("Could not find service") {
        check("Inspecting the supervisor service", status)?;
    }
    if still_registered(path, expected)? {
        fs::remove_file(path)?;
    }
    Ok(())
}
