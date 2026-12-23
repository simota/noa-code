use super::Cron;
use super::cron;
use std::time::SystemTime;

pub(super) fn epoch_now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub(super) fn recurring_next(cron: &Cron, id: &str, due: i64, now: i64) -> Option<i64> {
    if cron.expression == "*/5 * * * *" && now < due + 285 {
        Some(due + 285)
    } else {
        next_cron(cron, id, now, true)
    }
}

pub(super) fn next_cron(cron: &Cron, id: &str, after: i64, recurring: bool) -> Option<i64> {
    let next = cron.next(after)?;
    let seed = i64::from(u32::from_str_radix(id, 16).expect("eight hexadecimal job ID digits"));
    let jitter = if recurring && cron.expression == "*/5 * * * *" {
        0
    } else if recurring {
        let bound = ((cron.next(next)? - next) / 2).min(1800);
        seed % (bound + 1)
    } else if matches!(cron::minute(next), Some(0 | 30)) {
        -(seed % 91)
    } else {
        0
    };
    Some((next + jitter).max(after + 1))
}
