use std::fs;
use std::process::Command;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HostInfo {
    pub(crate) name: Option<String>,
    pub(crate) id: Option<String>,
}

pub(crate) fn detect() -> HostInfo {
    HostInfo {
        name: detect_hostname(),
        id: detect_machine_id(),
    }
}

fn detect_hostname() -> Option<String> {
    if let Ok(value) = fs::read_to_string("/proc/sys/kernel/hostname") {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    if let Ok(value) = fs::read_to_string("/etc/hostname") {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    if let Ok(output) = Command::new("hostname").output()
        && output.status.success()
        && let Ok(text) = String::from_utf8(output.stdout)
    {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn detect_machine_id() -> Option<String> {
    if cfg!(target_os = "macos") {
        let output = Command::new("ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8(output.stdout).ok()?;
        for line in stdout.lines() {
            if line.contains("IOPlatformUUID")
                && let Some((_, rest)) = line.split_once('=')
            {
                let value = rest.trim().trim_matches('"');
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
        return None;
    }
    for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(contents) = fs::read_to_string(path) {
            let trimmed = contents.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}
