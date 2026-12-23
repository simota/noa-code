use std::io;

pub(super) const SIGXCPU: i32 = 24;
pub(super) const RLIMIT_CPU: i32 = 0;
#[cfg(target_os = "linux")]
const RLIMIT_AS: i32 = 9;

#[repr(C)]
struct ResourceLimit {
    current: u64,
    maximum: u64,
}

unsafe extern "C" {
    fn setrlimit(resource: i32, limit: *const ResourceLimit) -> i32;
}

#[cfg(target_os = "linux")]
const PR_SET_PDEATHSIG: i32 = 1;
#[cfg(target_os = "linux")]
const SIGKILL: i32 = 9;

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn prctl(option: i32, ...) -> i32;
    fn getppid() -> i32;
}

pub(super) fn set_resource_limit(resource: i32, current: u64, maximum: u64) -> io::Result<()> {
    let limit = ResourceLimit { current, maximum };
    if unsafe { setrlimit(resource, &limit) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
pub(super) fn limit_address_space(memory_limit: u64) {
    let current = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("VmSize:")?
                    .trim()
                    .strip_suffix("kB")?
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
        });
    if let Some(kib) = current {
        let limit = kib.saturating_mul(1024).saturating_add(memory_limit);
        let _ = set_resource_limit(RLIMIT_AS, limit, limit);
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn limit_address_space(_memory_limit: u64) {}

#[cfg(target_os = "linux")]
pub(super) fn die_with_parent(parent: i32) -> io::Result<()> {
    if unsafe { prctl(PR_SET_PDEATHSIG, SIGKILL) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { getppid() } != parent {
        return Err(io::Error::other("the parent process exited"));
    }
    Ok(())
}
