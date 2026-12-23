use super::*;

static ACTIVITY: Mutex<Option<Activity>> = Mutex::new(None);

struct Activity {
    detail: String,
    pub(super) started: std::time::Instant,
}

pub fn begin_activity(detail: &str) {
    *ACTIVITY.lock().expect("activity lock") = Some(Activity {
        detail: crate::tui::safe_text(detail).replace('\n', " "),
        started: std::time::Instant::now(),
    });
}

pub fn set_activity(detail: &str) {
    if let Some(activity) = ACTIVITY.lock().expect("activity lock").as_mut() {
        activity.detail = crate::tui::safe_text(detail).replace('\n', " ");
    }
}

pub fn end_activity() {
    ACTIVITY.lock().expect("activity lock").take();
}

pub(in crate::tui) fn activity() -> Option<(String, u64)> {
    ACTIVITY
        .lock()
        .expect("activity lock")
        .as_ref()
        .map(|activity| {
            (
                activity.detail.clone(),
                activity.started.elapsed().as_secs(),
            )
        })
}

pub(in crate::tui) fn elapsed(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}
