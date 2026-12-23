use std::sync::atomic::Ordering;

use super::{Kind, Tasks};

impl Tasks {
    pub(crate) fn set_pressure_reap_disabled(&self, disabled: bool) {
        self.0
            .pressure_reap_disabled
            .store(disabled, Ordering::Release);
    }

    pub(super) fn pressure_reap_disabled(&self) -> bool {
        self.0.pressure_reap_disabled.load(Ordering::Acquire)
            || std::env::var_os("CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP")
                .is_some_and(|value| value == "1")
    }

    pub(crate) fn reap_idle_shells_under_pressure(
        &self,
        idle_duration: std::time::Duration,
        active_turn: bool,
        critical_pressure: bool,
        disabled: bool,
    ) -> Vec<String> {
        const IDLE_THRESHOLD: std::time::Duration = std::time::Duration::from_secs(30 * 60);
        if disabled || active_turn || !critical_pressure || idle_duration < IDLE_THRESHOLD {
            return Vec::new();
        }
        let data = self.0.data.lock().expect("background tasks");
        let has_running_subagent = !data.foreground_agents.is_empty()
            || data.inline_subagents.load(Ordering::Acquire) > 0
            || data
                .running
                .values()
                .any(|job| matches!(job.kind, Kind::Agent));
        if has_running_subagent {
            return Vec::new();
        }
        let mut reaped = Vec::new();
        for (id, job) in &data.running {
            if matches!(job.kind, Kind::Shell { .. }) {
                job.interrupt.request();
                reaped.push(id.clone());
            }
        }
        reaped
    }
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn parse_linux_pressure_critical(psi: Option<&str>, meminfo: Option<&str>) -> bool {
    if let Some(psi) = psi {
        for line in psi.lines() {
            let threshold = if line.starts_with("full ") {
                Some(50.0f64)
            } else if line.starts_with("some ") {
                Some(75.0f64)
            } else {
                None
            };
            if let Some(threshold) = threshold
                && line.split_whitespace().any(|token| {
                    token
                        .strip_prefix("avg10=")
                        .and_then(|value| value.parse::<f64>().ok())
                        .is_some_and(|avg| avg >= threshold)
                })
            {
                return true;
            }
        }
    }
    if let Some(meminfo) = meminfo {
        let mut total_kib = None;
        let mut avail_kib = None;
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kib = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok());
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kib = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok());
            }
        }
        if let (Some(total), Some(avail)) = (total_kib, avail_kib)
            && total > 0
            && avail < 512 * 1024
            && avail.saturating_mul(20) < total
        {
            return true;
        }
    }
    false
}

pub(super) fn os_critical_memory_pressure() -> bool {
    #[cfg(target_os = "linux")]
    {
        let psi = std::fs::read_to_string("/proc/pressure/memory").ok();
        let meminfo = std::fs::read_to_string("/proc/meminfo").ok();
        parse_linux_pressure_critical(psi.as_deref(), meminfo.as_deref())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("sysctl")
            .args(["-n", "kern.memorystatus_vm_pressure_level"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .parse::<u32>()
                    .ok()
            })
            .is_some_and(|level| level >= 4)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        false
    }
}
