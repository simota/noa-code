use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use noa_code_agent::{RecordedUsage, ScheduledRun, Session, SessionJournal};

use crate::{activity, usage_view};

const DAY_SECONDS: u64 = 86_400;
const MINIMUM_SHARE: u128 = 10;
const LOOP_ROWS: usize = 5;

#[derive(Clone, Copy)]
enum Period {
    Day,
    Week,
}

impl Period {
    fn seconds(self) -> u64 {
        match self {
            Self::Day => DAY_SECONDS,
            Self::Week => 7 * DAY_SECONDS,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Day => "Last 24 hours",
            Self::Week => "Last 7 days",
        }
    }
}

pub(crate) struct UsageReport {
    pub(crate) text: String,
    pub(crate) recommendations: Vec<Recommendation>,
}

pub(crate) enum UsageSource<'a> {
    Journal(&'a SessionJournal),
    Saved(&'a [RecordedUsage], &'a [ScheduledRun]),
}

impl UsageSource<'_> {
    pub(crate) fn report(self) -> (String, Vec<Recommendation>) {
        let [report] = self.reports([Period::Week]);
        (report.text, report.recommendations)
    }

    pub(crate) fn day_and_week(self) -> [UsageReport; 2] {
        self.reports([Period::Day, Period::Week])
    }

    fn reports<const N: usize>(self, periods: [Period; N]) -> [UsageReport; N] {
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return periods.map(|period| UsageReport {
                text: format!(
                    "Usage recommendations · {}\nThe local clock is unavailable.",
                    period.label()
                ),
                recommendations: Vec::new(),
            });
        };
        let mut usage = periods.map(|period| LocalUsage::new(now.as_secs(), period));
        let mut add = |entries: &[RecordedUsage], runs: &[ScheduledRun]| {
            for window in &mut usage {
                window.add(entries);
                window.add_runs(runs);
            }
        };
        let path = match self {
            Self::Journal(journal) => {
                add(&journal.recorded_usage(), &journal.context().scheduled_runs);
                journal.path()
            }
            Self::Saved(entries, runs) => {
                add(entries, runs);
                None
            }
        };
        let mut unreadable = 0;
        let available =
            activity::for_saved_usage(
                path,
                Session::read_usage_with_runs,
                |entries| match entries {
                    Ok(entries) => add(&entries.requests, &entries.scheduled_runs),
                    Err(_) => unreadable += 1,
                },
            );
        usage.map(|window| window.report(unreadable, available.is_ok()))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Recommendation {
    Effort,
    Fast,
}

impl Recommendation {
    pub(crate) fn command(self) -> &'static str {
        match self {
            Self::Effort => "/effort high",
            Self::Fast => "/fast off",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Effort => "Use high effort",
            Self::Fast => "Turn off fast mode",
        }
    }
}

#[derive(Default)]
struct Metric {
    requests: usize,
    tokens: u128,
}

impl Metric {
    fn add(&mut self, tokens: u128) {
        self.requests += 1;
        self.tokens = self.tokens.saturating_add(tokens);
    }

    fn request_label(&self) -> &'static str {
        if self.requests == 1 {
            "request"
        } else {
            "requests"
        }
    }

    fn share_of(&self, total: &Self) -> Option<u128> {
        self.tokens.saturating_mul(100).checked_div(total.tokens)
    }
}

struct LocalUsage {
    period: Period,
    start: u64,
    end: u64,
    seen: HashSet<String>,
    total: Metric,
    high_effort: Metric,
    fast: Metric,
    without_effort: usize,
    skills: BTreeMap<String, Metric>,
    subagents: BTreeMap<String, Metric>,
    plugins: BTreeMap<String, Metric>,
    mcp_servers: BTreeMap<String, Metric>,
    scheduled_runs: BTreeMap<Arc<str>, ScheduledRun>,
    scheduled_tokens: BTreeMap<String, u128>,
    without_mcp_attribution: usize,
    undated: usize,
}

impl LocalUsage {
    fn new(end: u64, period: Period) -> Self {
        Self {
            period,
            start: end.saturating_sub(period.seconds()),
            end,
            seen: HashSet::new(),
            total: Metric::default(),
            high_effort: Metric::default(),
            fast: Metric::default(),
            without_effort: 0,
            skills: BTreeMap::new(),
            subagents: BTreeMap::new(),
            plugins: BTreeMap::new(),
            mcp_servers: BTreeMap::new(),
            scheduled_runs: BTreeMap::new(),
            scheduled_tokens: BTreeMap::new(),
            without_mcp_attribution: 0,
            undated: 0,
        }
    }

    fn add(&mut self, entries: &[RecordedUsage]) {
        for entry in entries {
            let Some(activity) = &entry.activity else {
                self.undated += 1;
                continue;
            };
            if !(self.start..=self.end).contains(&activity.unix_seconds)
                || !self.seen.insert(activity.id.clone())
            {
                continue;
            }
            let tokens = usage_view::counts(&entry.tokens)
                .into_iter()
                .map(u128::from)
                .sum();
            self.total.add(tokens);
            match entry.effort.as_deref() {
                Some("max" | "xhigh") => self.high_effort.add(tokens),
                None => self.without_effort += 1,
                _ => {}
            }
            if entry.tokens.fast {
                self.fast.add(tokens);
            }
            if let Some(extensions) = &activity.extensions {
                for (usage, names) in [
                    (&mut self.skills, &extensions.skills),
                    (&mut self.plugins, &extensions.plugins),
                ] {
                    for name in names {
                        usage.entry(name.clone()).or_default().add(tokens);
                    }
                }
                if let Some(name) = &extensions.subagent {
                    self.subagents.entry(name.clone()).or_default().add(tokens);
                }
                if let Some(run) = &extensions.scheduled_run {
                    let total = self.scheduled_tokens.entry(run.clone()).or_default();
                    *total = total.saturating_add(tokens);
                }
            }
            if let Some(servers) = &activity.mcp_servers {
                for server in servers {
                    self.mcp_servers
                        .entry(server.clone())
                        .or_default()
                        .add(tokens);
                }
            } else {
                self.without_mcp_attribution += 1;
            }
        }
    }

    fn add_runs(&mut self, runs: &[ScheduledRun]) {
        for run in runs
            .iter()
            .filter(|run| (self.start..=self.end).contains(&run.unix_seconds))
        {
            self.scheduled_runs
                .entry(run.id.clone())
                .or_insert_with(|| run.clone());
        }
    }

    fn report(&self, unreadable: usize, available: bool) -> UsageReport {
        let mut report = format!("Usage recommendations · {}", self.period.label());
        if self.total.requests == 0 {
            report.push_str("\nNo dated usage recorded in this period.");
        } else {
            let _ = write!(
                report,
                "\nLocal records: {} model {} · {} tokens",
                self.total.requests,
                self.total.request_label(),
                self.total.tokens
            );
        }
        let mut recommendations = Vec::new();
        for (recommendation, metric) in [
            (Recommendation::Effort, &self.high_effort),
            (Recommendation::Fast, &self.fast),
        ] {
            let Some(share) = metric
                .share_of(&self.total)
                .filter(|share| *share >= MINIMUM_SHARE)
            else {
                continue;
            };
            let _ = write!(
                report,
                "\n  {share}% of recorded tokens · {} {} · {} · {}",
                metric.requests,
                metric.request_label(),
                recommendation.label(),
                recommendation.command()
            );
            recommendations.push(recommendation);
        }
        if self.total.requests != 0 && recommendations.is_empty() {
            report.push_str("\nNo usage recommendations for these records.");
        }
        if self.without_effort != 0 {
            let _ = write!(
                report,
                "\nRequests without recorded effort: {}",
                self.without_effort
            );
        }
        for (heading, usage) in [
            ("Skill usage", &self.skills),
            ("Subagent usage", &self.subagents),
            ("Plugin usage", &self.plugins),
            ("MCP server usage", &self.mcp_servers),
        ] {
            self.write_attribution(&mut report, heading, usage);
        }
        self.write_loops(&mut report);
        if self.without_mcp_attribution != 0 {
            let _ = write!(
                report,
                "\nRequests without MCP attribution: {}",
                self.without_mcp_attribution
            );
        }
        if self.undated != 0 {
            let _ = write!(report, "\nUndated usage entries omitted: {}", self.undated);
        }
        if unreadable != 0 {
            let _ = write!(
                report,
                "\nUnreadable session histories skipped: {unreadable}",
            );
        }
        if !available {
            report.push_str("\nSaved usage could not be listed. Totals cover available records.");
        }
        UsageReport {
            text: report,
            recommendations,
        }
    }

    fn write_attribution(
        &self,
        report: &mut String,
        heading: &str,
        usage: &BTreeMap<String, Metric>,
    ) {
        if usage.is_empty() {
            return;
        }
        let _ = write!(report, "\n\n{heading}");
        let mut entries: Vec<_> = usage.iter().collect();
        entries.sort_by_key(|(_, metric)| Reverse(metric.tokens));
        for (name, metric) in entries {
            let share = match metric.share_of(&self.total) {
                Some(0) if metric.tokens != 0 => "<1%".into(),
                Some(percent) => format!("{percent}%"),
                None => "share unavailable".into(),
            };
            let _ = write!(
                report,
                "\n  {name} · {share} · {} {} · {} tokens",
                metric.requests,
                metric.request_label(),
                metric.tokens
            );
        }
    }

    fn write_loops(&self, report: &mut String) {
        if self.scheduled_runs.is_empty() {
            return;
        }
        let mut by_prompt: BTreeMap<&str, (Metric, &ScheduledRun)> = BTreeMap::new();
        for run in self.scheduled_runs.values() {
            let (metric, latest) = by_prompt
                .entry(&run.prompt)
                .or_insert_with(|| (Metric::default(), run));
            metric.add(
                self.scheduled_tokens
                    .get(run.id.as_ref())
                    .copied()
                    .unwrap_or(0),
            );
            if run.unix_seconds > latest.unix_seconds {
                *latest = run;
            }
        }
        let mut rows: Vec<_> = by_prompt.into_iter().collect();
        rows.sort_by_key(|(_, (metric, _))| Reverse(metric.tokens));
        report.push_str("\n\nLoops");
        for (prompt, (metric, last)) in rows.iter().take(LOOP_ROWS) {
            let prompt =
                crate::tui::safe_text(&prompt.split_whitespace().collect::<Vec<_>>().join(" "));
            let run_label = if metric.requests == 1 { "run" } else { "runs" };
            let average = metric.tokens / metric.requests as u128;
            let age = activity::duration(self.end - last.unix_seconds);
            let _ = write!(
                report,
                "\n  {prompt} · {}\n    {} {run_label} · {} tokens · {average}/run · last run {age} ago",
                last.cadence, metric.requests, metric.tokens
            );
        }
        if rows.len() > LOOP_ROWS {
            let _ = write!(report, "\n  {} more", rows.len() - LOOP_ROWS);
        }
    }
}

#[cfg(test)]
mod tests {
    use noa_code_agent::RequestActivity;
    use noa_code_core::TokenUsage;

    use super::*;

    #[test]
    fn loops_rank_prompts_by_attributed_tokens_and_include_unmetered_runs() {
        let now = 700_000;
        let mut usage = LocalUsage::new(now, Period::Day);
        let run = |id: &str, prompt: &str, age| ScheduledRun {
            id: id.into(),
            prompt: prompt.into(),
            cadence: "Once".into(),
            unix_seconds: now - age,
        };
        let first = run("first", "Heavy check", 100);
        usage.add_runs(&[
            first.clone(),
            first,
            run("second", "Heavy check", 20),
            run("third", "A smaller check", 10),
            run("quiet", "B quiet check", 6),
            run("other-1", "C quiet check", 5),
            run("other-2", "D quiet check", 4),
            run("other-3", "E quiet check", 3),
            run("old", "Old check", DAY_SECONDS + 1),
        ]);
        let entry = |id: &str, run: &str, tokens| RecordedUsage {
            tokens: TokenUsage {
                input_tokens: Some(tokens),
                ..Default::default()
            },
            activity: Some(RequestActivity {
                id: id.into(),
                unix_seconds: now,
                mcp_servers: Some(Default::default()),
                cache_inputs: None,
                extensions: Some(Box::new(noa_code_agent::RequestExtensions {
                    scheduled_run: Some(run.into()),
                    ..Default::default()
                })),
            }),
            ..Default::default()
        };
        let copied = entry("parent-and-child", "first", 110);
        usage.add(&[
            copied.clone(),
            copied,
            entry("follow-up", "first", 90),
            entry("smaller", "third", 50),
        ]);
        let report = usage.report(0, true).text;
        let rows = report.split("\nLoops\n").nth(1).unwrap();
        assert!(
            rows.starts_with(
                "  Heavy check · Once\n    2 runs · 200 tokens · 100/run · last run 20s ago"
            ),
            "{rows}"
        );
        assert!(
            rows.contains("B quiet check · Once\n    1 run · 0 tokens"),
            "{rows}"
        );
        assert!(rows.ends_with("  1 more"), "{rows}");
        assert!(!rows.contains("Old check"), "{rows}");
    }

    #[test]
    fn doctor_usage_uses_a_rolling_window_and_deduplicates_attributed_requests() {
        let now = Period::Week.seconds() + 50;
        let mut usage = LocalUsage::new(now, Period::Week);
        let entry = |id: &str, unix_seconds, tokens, effort: Option<&str>, fast| RecordedUsage {
            tokens: TokenUsage {
                input_tokens: Some(tokens),
                cache_read_input_tokens: Some(tokens),
                fast,
                ..TokenUsage::default()
            },
            effort: effort.map(str::to_owned),
            activity: Some(RequestActivity {
                id: id.to_owned(),
                unix_seconds,
                mcp_servers: None,
                cache_inputs: None,
                extensions: None,
            }),
            ..RecordedUsage::default()
        };
        let copied = entry("copied", 50, 20, Some("xhigh"), true);
        usage.add(&[
            copied.clone(),
            entry("old", 49, 200, Some("max"), true),
            entry("future", now + 1, 200, Some("max"), true),
            entry("default", now, 80, None, false),
        ]);
        usage.add(&[copied, RecordedUsage::default()]);
        let UsageReport {
            text: report,
            recommendations,
        } = usage.report(0, true);
        assert!(report.contains("2 model requests · 100 tokens"), "{report}");
        assert_eq!(
            report.matches("20% of recorded tokens").count(),
            2,
            "{report}"
        );
        assert!(
            report.contains("Requests without recorded effort: 1"),
            "{report}"
        );
        assert!(
            report.contains("Undated usage entries omitted: 1"),
            "{report}"
        );
        assert_eq!(
            recommendations
                .into_iter()
                .map(Recommendation::command)
                .collect::<Vec<_>>(),
            ["/effort high", "/fast off"]
        );

        let mut empty = LocalUsage::new(now, Period::Day);
        empty.add(&[entry("no_tokens", now, 0, Some("max"), true)]);
        let UsageReport {
            text: report,
            recommendations,
        } = empty.report(0, true);
        assert!(report.contains("1 model request · 0 tokens"), "{report}");
        assert!(recommendations.is_empty());
    }
}
