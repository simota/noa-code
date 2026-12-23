use std::collections::BTreeSet;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::sync::OnceLock;
use std::sync::RwLock;

const GIB: u64 = 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProcessKind {
    Tool,
    Mcp,
    Lsp,
    Hooks,
    Plugin,
    Helper,
    Agent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryLimitConfig {
    Unset,
    Off,
    Bytes(u64),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CgroupExclude {
    excluded: BTreeSet<ProcessKind>,
}

impl CgroupExclude {
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("none") {
            return Self::default();
        }
        if trimmed.eq_ignore_ascii_case("all-new") {
            return Self {
                excluded: BTreeSet::from([
                    ProcessKind::Mcp,
                    ProcessKind::Lsp,
                    ProcessKind::Hooks,
                    ProcessKind::Plugin,
                    ProcessKind::Helper,
                    ProcessKind::Agent,
                ]),
            };
        }
        let mut excluded = BTreeSet::new();
        for token in trimmed.split(',') {
            match token.trim().to_ascii_lowercase().as_str() {
                "mcp" => {
                    excluded.insert(ProcessKind::Mcp);
                }
                "lsp" => {
                    excluded.insert(ProcessKind::Lsp);
                }
                "hooks" => {
                    excluded.insert(ProcessKind::Hooks);
                }
                "plugin" => {
                    excluded.insert(ProcessKind::Plugin);
                }
                "helper" => {
                    excluded.insert(ProcessKind::Helper);
                }
                "agent" => {
                    excluded.insert(ProcessKind::Agent);
                }
                _ => {}
            }
        }
        Self { excluded }
    }

    pub fn should_cap(&self, kind: ProcessKind, permission_gating: bool) -> bool {
        if permission_gating {
            return false;
        }
        if kind == ProcessKind::Tool {
            return true;
        }
        !self.excluded.contains(&kind)
    }
}

pub fn parse_memory_limit(raw: &str) -> MemoryLimitConfig {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return MemoryLimitConfig::Unset;
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no" | "none"
    ) {
        return MemoryLimitConfig::Off;
    }
    let (digits, scale) = match trimmed.as_bytes().last() {
        Some(b'k' | b'K') => (&trimmed[..trimmed.len() - 1], 1024u64),
        Some(b'm' | b'M') => (&trimmed[..trimmed.len() - 1], 1024u64 * 1024),
        Some(b'g' | b'G') => (&trimmed[..trimmed.len() - 1], 1024u64 * 1024 * 1024),
        Some(b't' | b'T') => (&trimmed[..trimmed.len() - 1], 1024u64 * 1024 * 1024 * 1024),
        _ => (trimmed, 1u64),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return MemoryLimitConfig::Unset;
    }
    let Ok(count) = digits.parse::<u64>() else {
        return MemoryLimitConfig::Unset;
    };
    if count == 0 {
        return MemoryLimitConfig::Off;
    }
    match count.checked_mul(scale) {
        Some(bytes) => MemoryLimitConfig::Bytes(bytes),
        None => MemoryLimitConfig::Unset,
    }
}

static CONFIGURED_LIMIT: RwLock<Option<String>> = RwLock::new(None);
static CONFIGURED_EXCLUDE: RwLock<Option<String>> = RwLock::new(None);

pub fn set_configured_limit(raw: Option<String>) {
    *CONFIGURED_LIMIT.write().expect("cgroup limit") = raw;
}

pub fn set_configured_exclude(raw: Option<String>) {
    *CONFIGURED_EXCLUDE.write().expect("cgroup exclude") = raw;
}

#[cfg(target_os = "linux")]
fn effective_limit() -> MemoryLimitConfig {
    let raw = CONFIGURED_LIMIT
        .read()
        .expect("cgroup limit")
        .clone()
        .or_else(|| std::env::var("CLAUDE_CODE_TOOL_MEMORY_LIMIT").ok());
    raw.as_deref()
        .map(parse_memory_limit)
        .unwrap_or(MemoryLimitConfig::Unset)
}

fn effective_exclude() -> CgroupExclude {
    let raw = CONFIGURED_EXCLUDE
        .read()
        .expect("cgroup exclude")
        .clone()
        .or_else(|| std::env::var("CLAUDE_CODE_TOOL_MEMORY_CGROUP_EXCLUDE").ok());
    raw.as_deref().map(CgroupExclude::parse).unwrap_or_default()
}

#[cfg(target_os = "linux")]
struct CgroupHandle {
    procs_path: std::path::PathBuf,
}

#[cfg(target_os = "linux")]
static SESSION_CGROUP: OnceLock<Option<CgroupHandle>> = OnceLock::new();

#[cfg(target_os = "linux")]
fn init_cgroup() -> Option<CgroupHandle> {
    let MemoryLimitConfig::Bytes(limit) = effective_limit() else {
        return None;
    };
    let cgroup_file = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let rel = cgroup_file
        .lines()
        .find_map(|line| line.strip_prefix("0::"))?;
    let base = std::path::Path::new("/sys/fs/cgroup").join(rel.trim_start_matches('/'));
    let child = base.join(format!("noa-code-tools-{}", std::process::id()));
    std::fs::create_dir_all(&child).ok()?;
    std::fs::write(child.join("memory.max"), format!("{limit}\n")).ok()?;
    Some(CgroupHandle {
        procs_path: child.join("cgroup.procs"),
    })
}

pub fn attach_pid(pid: Option<u32>, kind: ProcessKind, permission_gating: bool) {
    let Some(pid) = pid else {
        return;
    };
    if !effective_exclude().should_cap(kind, permission_gating) {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(handle) = SESSION_CGROUP.get_or_init(init_cgroup) {
            let _ = std::fs::write(&handle.procs_path, format!("{pid}\n"));
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
    }
}

pub fn parse_whole_gib(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok().filter(|&gib| gib > 0)
}

pub fn parse_df_available_bytes(output: &str) -> Option<u64> {
    let line = output.lines().nth(1)?;
    let avail_kib = line.split_whitespace().nth(3)?.parse::<u64>().ok()?;
    avail_kib.checked_mul(1024)
}

pub fn parse_meminfo_available_bytes(text: &str) -> Option<u64> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemAvailable:") {
            let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return kib.checked_mul(1024);
        }
    }
    None
}

fn free_disk_bytes(cwd: &Path) -> Option<u64> {
    let output = std::process::Command::new("df")
        .arg("-Pk")
        .arg(cwd)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_df_available_bytes(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(target_os = "linux")]
fn available_memory_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    parse_meminfo_available_bytes(&text)
}

#[cfg(not(target_os = "linux"))]
fn available_memory_bytes() -> Option<u64> {
    None
}

pub fn resource_warnings_for(
    disk_threshold_gib: Option<u64>,
    free_disk: Option<u64>,
    memory_threshold_gib: Option<u64>,
    available_memory: Option<u64>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if let (Some(threshold), Some(free)) = (disk_threshold_gib, free_disk)
        && free < threshold.saturating_mul(GIB)
    {
        let free_gib = free as f64 / GIB as f64;
        warnings.push(format!(
            "<system-reminder>\nLow disk space warning: {free_gib:.1} GiB free on the working directory's filesystem (below the {threshold} GiB threshold).\n</system-reminder>"
        ));
    }
    if let (Some(threshold), Some(available)) = (memory_threshold_gib, available_memory)
        && available < threshold.saturating_mul(GIB)
    {
        let avail_gib = available as f64 / GIB as f64;
        warnings.push(format!(
            "<system-reminder>\nLow memory warning: {avail_gib:.1} GiB available memory (below the {threshold} GiB threshold).\n</system-reminder>"
        ));
    }
    warnings
}

pub fn launch_resource_warnings(cwd: &Path) -> Vec<String> {
    let disk_threshold = std::env::var("CLAUDE_CODE_WARN_DISK_FREE_GIB")
        .ok()
        .and_then(|value| parse_whole_gib(&value));
    let mem_threshold = std::env::var("CLAUDE_CODE_WARN_MEMORY_FREE_GIB")
        .ok()
        .and_then(|value| parse_whole_gib(&value));
    let free_disk = disk_threshold.and_then(|_| free_disk_bytes(cwd));
    let avail_mem = mem_threshold.and_then(|_| available_memory_bytes());
    resource_warnings_for(disk_threshold, free_disk, mem_threshold, avail_mem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_limit_and_cgroup_exclude_parse_documented_values() {
        assert_eq!(parse_memory_limit("4G"), MemoryLimitConfig::Bytes(4 * GIB));
        assert_eq!(
            parse_memory_limit("512M"),
            MemoryLimitConfig::Bytes(512 * 1024 * 1024)
        );
        assert_eq!(parse_memory_limit("65536"), MemoryLimitConfig::Bytes(65536));
        assert_eq!(parse_memory_limit("0"), MemoryLimitConfig::Off);
        assert_eq!(parse_memory_limit("off"), MemoryLimitConfig::Off);
        assert_eq!(parse_memory_limit("false"), MemoryLimitConfig::Off);
        assert_eq!(parse_memory_limit("no"), MemoryLimitConfig::Off);
        assert_eq!(parse_memory_limit("none"), MemoryLimitConfig::Off);
        assert_eq!(parse_memory_limit("4e9"), MemoryLimitConfig::Unset);
        assert_eq!(parse_memory_limit("-1G"), MemoryLimitConfig::Unset);

        let exclude = CgroupExclude::parse("mcp, lsp, unknown");
        assert!(!exclude.should_cap(ProcessKind::Mcp, false));
        assert!(!exclude.should_cap(ProcessKind::Lsp, false));
        assert!(exclude.should_cap(ProcessKind::Hooks, false));
        assert!(!exclude.should_cap(ProcessKind::Hooks, true));
        assert!(exclude.should_cap(ProcessKind::Tool, false));

        let all_new = CgroupExclude::parse("all-new");
        assert!(all_new.should_cap(ProcessKind::Tool, false));
        assert!(!all_new.should_cap(ProcessKind::Mcp, false));
        assert!(!all_new.should_cap(ProcessKind::Hooks, false));

        let none = CgroupExclude::parse("none");
        assert!(none.should_cap(ProcessKind::Mcp, false));
        assert!(none.should_cap(ProcessKind::Lsp, false));
        assert!(!none.should_cap(ProcessKind::Hooks, true));
    }

    #[test]
    fn resource_warnings_parse_plain_digits_and_emit_system_reminders() {
        assert_eq!(parse_whole_gib("10"), Some(10));
        assert_eq!(parse_whole_gib("0"), None);
        assert_eq!(parse_whole_gib("10G"), None);
        assert_eq!(parse_whole_gib(" 10 "), None);
        assert_eq!(parse_whole_gib("-1"), None);

        let df_sample = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda1 1000000 500000 2097152 50% /\n";
        assert_eq!(parse_df_available_bytes(df_sample), Some(2 * GIB));

        let meminfo_sample =
            "MemTotal: 16777216 kB\nMemFree: 1048576 kB\nMemAvailable: 3145728 kB\n";
        assert_eq!(parse_meminfo_available_bytes(meminfo_sample), Some(3 * GIB));

        let reminders = resource_warnings_for(Some(10), Some(2 * GIB), Some(4), Some(3 * GIB));
        assert_eq!(reminders.len(), 2);
        assert!(
            reminders[0].contains("<system-reminder>") && reminders[0].contains("2.0 GiB free")
        );
        assert!(
            reminders[1].contains("<system-reminder>")
                && reminders[1].contains("3.0 GiB available")
        );

        let none = resource_warnings_for(Some(1), Some(2 * GIB), Some(2), Some(3 * GIB));
        assert!(none.is_empty());
    }
}
