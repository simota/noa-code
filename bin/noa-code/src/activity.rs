use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use noa_code_agent::{RecordedUsage, Session, SessionJournal};

use crate::managed_sessions::Store;
use crate::tui::safe_text;
use crate::usage_view::{counts, display_counts};

const DAY: u64 = 86_400;

#[derive(Clone, Copy)]
pub enum Period {
    All,
    Week,
    Month,
}

impl Period {
    pub const OPTIONS: [Self; 3] = [Self::All, Self::Week, Self::Month];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All time",
            Self::Week => "Last 7 days",
            Self::Month => "Last 30 days",
        }
    }

    fn start(self, today: u64) -> u64 {
        match self {
            Self::All => 0,
            Self::Week => today.saturating_sub(6),
            Self::Month => today.saturating_sub(29),
        }
    }
}

#[derive(Default)]
struct Daily {
    replies: u64,
    tokens: [u64; 4],
    models: BTreeMap<String, u64>,
}

impl Daily {
    fn add(&mut self, usage: &RecordedUsage) {
        self.replies += 1;
        let tokens = counts(&usage.tokens);
        add_counts(&mut self.tokens, tokens);
        if let Some(model) = &usage.model {
            let total = self.models.entry(model.clone()).or_default();
            *total = total.saturating_add(sum_counts(tokens));
        }
    }
}

pub struct Activity {
    today: u64,
    seen: HashSet<String>,
    days: BTreeMap<u64, Daily>,
    sessions: Vec<Vec<u64>>,
    undated_sessions: usize,
    skipped_sessions: usize,
}

impl Activity {
    fn new(today: u64) -> Self {
        Self {
            today,
            seen: HashSet::new(),
            days: BTreeMap::new(),
            sessions: Vec::new(),
            undated_sessions: 0,
            skipped_sessions: 0,
        }
    }

    pub fn load(current: &SessionJournal) -> io::Result<Self> {
        Self::load_with_usage(current.path(), &current.recorded_usage())
    }

    pub(crate) fn load_with_usage(
        transcript: Option<&Path>,
        recorded_usage: &[RecordedUsage],
    ) -> io::Result<Self> {
        let today = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs()
            / DAY;
        let mut activity = Self::new(today);
        activity.add_session(recorded_usage);
        for_saved_usage(transcript, Session::read_usage, |usage| match usage {
            Ok(usage) => activity.add_session(&usage),
            Err(_) => activity.skipped_sessions += 1,
        })?;
        Ok(activity)
    }

    fn add_session(&mut self, usage: &[RecordedUsage]) {
        let mut timestamps = Vec::new();
        let mut has_undated = false;
        for reply in usage {
            let Some(activity) = &reply.activity else {
                has_undated = true;
                continue;
            };
            let day = activity.unix_seconds / DAY;
            if day > self.today {
                has_undated = true;
                continue;
            }
            timestamps.push(activity.unix_seconds);
            if self.seen.insert(activity.id.clone()) {
                self.days.entry(day).or_default().add(reply);
            }
        }
        self.undated_sessions += usize::from(has_undated);
        if !timestamps.is_empty() {
            timestamps.sort_unstable();
            self.sessions.push(timestamps);
        }
    }

    pub fn report(&self, period: Period) -> String {
        let mut report = format!("Local activity · {} (UTC)", period.label());
        let start = period.start(self.today);
        let days = self.days.range(start..=self.today);
        if let Some((&first, _)) = days.clone().next() {
            let mut total = [0; 4];
            let mut models: BTreeMap<&str, u64> = BTreeMap::new();
            let mut replies = 0;
            let mut active_days = 0;
            let mut longest = 0;
            let mut streak = 0;
            let mut last = None;
            for (&date, day) in days.clone() {
                replies += day.replies;
                add_counts(&mut total, day.tokens);
                for (model, tokens) in &day.models {
                    let count = models.entry(model).or_default();
                    *count = count.saturating_add(*tokens);
                }
                active_days += 1;
                streak = if last == date.checked_sub(1) {
                    streak + 1
                } else {
                    1
                };
                longest = longest.max(streak);
                last = Some(date);
            }
            let current = if last.is_some_and(|date| date >= self.today.saturating_sub(1)) {
                streak
            } else {
                0
            };
            let spans = self.sessions.iter().filter_map(|timestamps| {
                let index = timestamps.partition_point(|seconds| seconds / DAY < start);
                Some(timestamps.last()? - timestamps.get(index)?)
            });
            let (sessions, longest_span) =
                spans.fold((0, 0), |(count, span), next| (count + 1, span.max(next)));
            let _ = write!(
                report,
                "\nSessions: {sessions}   Model replies: {replies}\nTotal tokens: {}\nUsage: {}\nActive days: {active_days}/{}   Current streak: {current}   Longest streak: {longest}\nLongest recorded span: {}",
                sum_counts(total),
                display_counts(total),
                self.today
                    - if matches!(period, Period::All) {
                        first
                    } else {
                        start
                    }
                    + 1,
                duration(longest_span)
            );
            if let Some((model, _)) = models.into_iter().max_by_key(|(_, tokens)| *tokens) {
                let _ = write!(report, "\nMost-used model: {}", safe_text(model));
            }
            let (&busiest, peak) = days
                .clone()
                .max_by_key(|(date, day)| (day.replies, Reverse(**date)))
                .expect("activity for the period");
            let _ = write!(
                report,
                "\nMost active day: {} ({})",
                day_label(self.today - busiest),
                peak.replies
            );
            report.push_str("\n\nDaily activity");
            for (&date, day) in days.rev() {
                let label = day_label(self.today - date);
                let bar =
                    (u128::from(day.replies) * 10).div_ceil(u128::from(peak.replies)) as usize;
                let _ = write!(
                    report,
                    "\n  {label:<15} {} {}",
                    "▰".repeat(bar),
                    day.replies
                );
            }
        } else {
            report.push_str("\nNo activity recorded for this period.");
        }
        if self.undated_sessions > 0 {
            let _ = write!(
                report,
                "\nSessions with undated replies: {}",
                self.undated_sessions
            );
        }
        if self.skipped_sessions > 0 {
            let _ = write!(
                report,
                "\nSkipped unreadable sessions: {}",
                self.skipped_sessions
            );
        }
        report
    }
}

pub(crate) fn for_saved_usage<T>(
    active_path: Option<&std::path::Path>,
    read: impl Fn(&std::path::Path) -> io::Result<T>,
    mut visit: impl FnMut(io::Result<T>),
) -> io::Result<()> {
    let active_path = active_path.and_then(|path| path.canonicalize().ok());
    for path in Store::from_environment()?.paths(true)? {
        if active_path.as_ref().is_some_and(|active| {
            active == &path || path.canonicalize().is_ok_and(|path| &path == active)
        }) {
            continue;
        }
        visit(read(&path));
    }
    Ok(())
}

fn day_label(days_ago: u64) -> String {
    match days_ago {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        days => format!("{days} days ago"),
    }
}

fn add_counts(total: &mut [u64; 4], counts: [u64; 4]) {
    for (total, count) in total.iter_mut().zip(counts) {
        *total = total.saturating_add(count);
    }
}

fn sum_counts(counts: [u64; 4]) -> u64 {
    counts.into_iter().fold(0, u64::saturating_add)
}

pub(crate) fn duration(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_code_agent::RequestActivity;
    use noa_code_core::TokenUsage;

    fn reply(id: &str, day: u64, tokens: u64) -> RecordedUsage {
        RecordedUsage {
            model: Some("claude-sonnet-5-5".into()),
            tokens: TokenUsage {
                input_tokens: Some(tokens),
                ..TokenUsage::default()
            },
            activity: Some(RequestActivity {
                id: id.into(),
                unix_seconds: day * DAY,
                mcp_servers: None,
                cache_inputs: None,
                extensions: None,
            }),
            ..RecordedUsage::default()
        }
    }

    #[test]
    fn period_totals_count_copied_replies_once_and_keep_sessions_distinct() {
        let mut activity = Activity::new(100);
        let shared = reply("shared", 99, 5);
        activity.add_session(&[
            shared.clone(),
            reply("recent", 100, 20),
            reply("past", 92, 10),
        ]);
        activity.add_session(&[shared, reply("older", 65, 5)]);
        activity.add_session(&[RecordedUsage::default()]);
        let all = activity.report(Period::All);
        let week = activity.report(Period::Week);
        let month = activity.report(Period::Month);
        assert!(all.contains("Sessions: 2   Model replies: 4"));
        assert!(all.contains("Total tokens: 40"));
        assert!(all.contains("Active days: 4/36   Current streak: 2   Longest streak: 2"));
        assert!(all.contains("Sessions with undated replies: 1"));
        assert!(week.contains("Last 7 days"));
        assert!(week.contains("Model replies: 2\nTotal tokens: 25"));
        assert!(month.contains("Last 30 days"));
        assert!(month.contains("Model replies: 3\nTotal tokens: 35"));
    }
}
