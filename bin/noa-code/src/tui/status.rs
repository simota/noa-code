use std::cell::RefCell;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::style::Color;
use noa_code_anthropic::FastModeCooldown;
use noa_code_core::{StopReason, TokenUsage};
use unicode_width::UnicodeWidthStr;

use super::{clip_with_ellipsis, label, label_in_color, safe_text, theme};
use crate::background_sessions::pull_requests::{BranchIndicator, BranchStatus, BranchWatch};
use crate::background_tasks::Job;
use crate::permission_controls::Controls;
use crate::sessions::ConversationState;
use crate::settings::GlobalUiPreferences;
use crate::task_list::Board;

const SEPARATOR: &str = " · ";

pub(super) struct BranchFooterState {
    watch: Option<BranchWatch>,
    value: Option<BranchIndicator>,
    recheck_traffic_at: Instant,
    lookup_allowed: bool,
    lookup_disabled: Box<dyn FnMut() -> bool + Send>,
    pr_url_template: Option<Arc<str>>,
    global_ui: Arc<GlobalUiPreferences>,
}

impl BranchFooterState {
    pub(super) fn new(
        settings: &crate::settings::Settings,
        pr_url_template: Option<Arc<str>>,
    ) -> Self {
        Self {
            watch: None,
            value: None,
            recheck_traffic_at: Instant::now(),
            lookup_allowed: true,
            pr_url_template,
            global_ui: settings.global_ui_preferences().clone(),
            lookup_disabled: Box::new(settings.nonessential_traffic_monitor()),
        }
    }

    fn indicator(&self) -> Option<&BranchIndicator> {
        if self.global_ui.pr_status_footer_enabled() {
            self.value.as_ref()
        } else {
            None
        }
    }
}

pub(super) struct BranchFooter<'a> {
    state: &'a RefCell<BranchFooterState>,
    cwd: &'a Path,
    permissions: &'a Controls,
    tasks: &'a crate::background_tasks::Tasks,
}

impl<'a> BranchFooter<'a> {
    pub(super) fn new(
        state: Option<&'a RefCell<BranchFooterState>>,
        cwd: &'a Path,
        permissions: Option<&'a Controls>,
        tasks: &'a crate::background_tasks::Tasks,
    ) -> Option<Self> {
        Some(Self {
            state: state?,
            cwd,
            permissions: permissions?,
            tasks,
        })
    }

    pub(super) fn tick(&self) -> bool {
        let mut state = self.state.borrow_mut();
        if !state.global_ui.pr_status_footer_enabled() {
            state.watch = None;
            return state.value.take().is_some();
        }
        let now = Instant::now();
        if now >= state.recheck_traffic_at {
            state.lookup_allowed = !(state.lookup_disabled)();
            state.recheck_traffic_at = now + Duration::from_secs(2);
        }
        if !state.lookup_allowed {
            state.watch = None;
            return state.value.take().is_some();
        }
        if state
            .watch
            .as_ref()
            .is_none_or(|watch| !watch.in_directory(self.cwd))
        {
            state.watch = Some(BranchWatch::start(
                self.cwd.to_owned(),
                self.permissions.clone(),
                self.tasks.branch_refresh().clone(),
            ));
        }
        let value = state.watch.as_ref().and_then(BranchWatch::value);
        let changed = state.value != value;
        state.value = value;
        changed
    }

    pub(super) fn value(&self) -> Option<BranchStatus> {
        match self.state.borrow().indicator()? {
            BranchIndicator::Request(request) => Some(request.clone()),
            _ => None,
        }
    }

    fn push_to(&self, row: &mut StatusRow) -> bool {
        let state = self.state.borrow();
        state
            .indicator()
            .is_some_and(|branch| row.push_branch(branch, state.pr_url_template.as_deref()))
    }
}

pub(super) fn working_row(
    width: usize,
    goal_seconds: Option<u64>,
    branch: Option<&BranchFooter<'_>>,
) -> Option<StatusRow> {
    let mut row = StatusRow::new(width);
    if let Some(seconds) = goal_seconds {
        row.push_goal(seconds);
    }
    if let Some(branch) = branch {
        branch.push_to(&mut row);
    }
    (!row.parts.is_empty()).then_some(row)
}

pub(super) fn queued_row(width: usize, queued: &[String]) -> Option<StatusRow> {
    let (next, waiting) = queued.split_first()?;
    let recall = "↑ edit";
    let mut row = StatusRow::new(width);
    if waiting.is_empty() {
        row.push_clipped("Queued", Color::Yellow, 1);
    } else {
        row.push_clipped(&format!("{} queued", queued.len()), Color::Yellow, 1);
    }
    let room = row
        .remaining()
        .saturating_sub(SEPARATOR.width() + recall.width());
    if room >= 12 {
        row.push(&clip_with_ellipsis(next, room), Color::White);
        row.push(recall, Color::Grey);
    } else {
        row.push_clipped(next, Color::White, 1);
    }
    Some(row)
}

pub(super) fn metrics_row(
    width: usize,
    input: &serde_json::Value,
    working: bool,
) -> Option<StatusRow> {
    let mut row = StatusRow::new(width);
    let cost = &input["cost"];
    let route = &input["routing"];
    let mut reserve = 0;
    let mut usage = None;
    if cost["requests"].as_u64().unwrap_or(0) > 0 {
        let amount = cost["total_cost_usd"].as_f64()?;
        let incomplete = cost["unpriced"].as_u64().unwrap_or(0) > 0;
        let price = match (incomplete, amount) {
            (true, 0.0) => "Cost n/a".to_owned(),
            _ => {
                let more = if incomplete { "+" } else { "" };
                if amount > 0.0 && amount < 0.0001 {
                    format!("<$0.0001{more}")
                } else {
                    format!("~${amount:.4}{more}")
                }
            }
        };
        let input_count = token_count(cost["total_input_tokens"].as_u64()?);
        let output_count = token_count(cost["total_output_tokens"].as_u64()?);
        let mut tokens = format!("Σ {input_count} in {output_count} out");
        if tokens.width() + price.width() + 2 * SEPARATOR.width() + 12 > width {
            tokens = format!("↑{input_count} ↓{output_count}");
        }
        reserve = tokens.width() + price.width() + 2 * SEPARATOR.width();
        usage = Some((tokens, price, incomplete));
    }
    if let Some(model) = route["model"].as_str() {
        let fallback = route["fallback"] == true;
        let color = if fallback { Color::Yellow } else { Color::Cyan };
        let label = route["difficulty"].as_str().unwrap_or("");
        let decision = if fallback { "fallback" } else { label };
        let elapsed = route["duration_ms"].as_u64()?;
        let model = model.replace(char::is_control, " ");
        let mut path = format!("Jev {decision} {elapsed}ms → {model}");
        if let Some(current) = input["model"]["id"].as_str().filter(|id| *id != model) {
            path.push_str(" → ");
            path.push_str(&current.replace(char::is_control, " "));
        }
        let available = width.saturating_sub(reserve);
        let short = format!("Jev {decision}");
        if path.width() <= available {
            row.push(&path, color);
        } else if short.width() <= available || reserve == 0 {
            row.push_clipped(&short, color, 3);
        } else if available >= 3 {
            row.push("Jev", color);
        } else if width < reserve.saturating_sub(SEPARATOR.width()) {
            row.push(&short, color);
        }
    } else if working && input["model"]["id"] == "auto" {
        row.push_clipped("Jev · classifying…", Color::Cyan, 3);
    }
    if let Some((tokens, price, incomplete)) = usage {
        row.push(&tokens, Color::Grey);
        row.push(
            &price,
            if incomplete {
                Color::Yellow
            } else {
                Color::Green
            },
        );
        let context_width = match input["context_window"]["used_percentage"].as_u64() {
            Some(used @ ..=100) => SEPARATOR.width() + format!("Context {used}%").width(),
            _ => 0,
        };
        if let Some(ms) = cost["total_api_duration_ms"].as_u64().filter(|ms| *ms > 0)
            && let label = format!("API {:.1}s", ms as f64 / 1000.0)
            && label.width() + context_width <= row.remaining()
        {
            row.push(&label, Color::Grey);
        }
    }
    if let Some(used) = input["context_window"]["used_percentage"]
        .as_u64()
        .filter(|n| *n <= 100)
    {
        let color = match used {
            90.. => Color::Red,
            75.. => Color::Yellow,
            _ => Color::Cyan,
        };
        let filled = ((used + 5) / 10) as usize;
        let meter = format!(
            "Context {}{} {used}%",
            "━".repeat(filled),
            "┄".repeat(10 - filled)
        );
        if !super::surface::enabled(width) || !row.push(&meter, color) {
            row.push(&format!("Context {used}%"), color);
        }
    }
    (!row.parts.is_empty()).then_some(row)
}

pub(super) fn goal_label(seconds: u64, width: usize) -> Option<String> {
    let (minutes, seconds) = (seconds / 60, seconds % 60);
    let full = format!("Goal active · {minutes}m {seconds:02}s");
    if full.width() <= width {
        return Some(full);
    }
    let compact = format!("Goal {minutes}:{seconds:02}");
    (compact.width() <= width).then_some(compact)
}

pub(super) struct StatusLine<'a> {
    pub state: &'a ConversationState,
    pub(super) verbose: bool,
    pub model: &'a str,
    pub fast_cooldown: Option<&'a FastModeCooldown>,
    pub ultrathink: bool,
    pub permissions: &'static str,
    pub workspace: &'a str,
    pub skill: Option<&'a str>,
    pub usage: Option<TokenUsage>,
    pub(super) goal_started_at: Option<Instant>,
    pub teammate: Option<&'a Job>,
    pub(super) command: Option<super::status_command::Frame<'a>>,
    pub(super) branch: Option<BranchFooter<'a>>,
    pub(super) pr_url_template: Option<Arc<str>>,
    pub(super) max_prose_width: Option<usize>,
    pub(super) time_format: &'a crate::wall_clock::TimeFormat,
    pub(super) footer_links: Option<&'a super::footer_links::Shared>,
}

impl StatusLine<'_> {
    pub(super) fn rows(&self, width: usize, show_details: bool) -> Vec<StatusRow> {
        if let Some(teammate) = self.teammate {
            let mut recipient = StatusRow::new(width);
            recipient.push_clipped(
                &format!("To {}", safe_text(teammate.teammate_name())),
                Color::Cyan,
                1,
            );
            recipient.push(teammate.teammate_status(), Color::Grey);
            recipient.push_permission(teammate.next_teammate_permission_mode().name());
            recipient.push("/team · Ctrl+O history", Color::Grey);
            let mut rows = vec![recipient];
            if show_details
                && let Some(reply) = teammate
                    .teammate_transcript()
                    .and_then(|transcript| transcript.latest_reply())
            {
                let mut preview = StatusRow::new(width);
                preview.push_clipped(&reply, Color::White, 1);
                rows.push(preview);
            }
            return rows;
        }
        let (state, color) = activity(self.state);
        let mut primary = StatusRow::new(width);
        primary.push_clipped(&format!("● {state}"), color, 1);
        primary.push_permission(self.permissions);
        if let Some(cooldown) = self.fast_cooldown {
            if cooldown.until().is_some() {
                primary.push("↯", Color::Grey);
            } else {
                primary.push_in_color(
                    "↯",
                    theme::custom_color(theme::Token::FastMode)
                        .unwrap_or_else(|| theme::color(Color::Cyan)),
                );
            }
        }
        let goal_seconds = self
            .goal_started_at
            .map(|started| started.elapsed().as_secs());
        let goal_in_primary = goal_seconds.is_some_and(|seconds| primary.push_goal(seconds));
        let model = self.model.replace(char::is_control, " ");
        let fitted = model_names(&model)
            .into_iter()
            .find(|name| name.width() <= primary.remaining());
        let model_in_details = show_details && fitted.is_none();
        match fitted {
            Some(name) => {
                primary.push(name, Color::Cyan);
            }
            None if !model_in_details => {
                let name = model_names(&model).pop().unwrap_or(model.as_str());
                primary.push_clipped(name, Color::Cyan, 5);
            }
            None => {}
        }
        let branch_in_primary = self
            .branch
            .as_ref()
            .is_some_and(|branch| branch.push_to(&mut primary));
        let mut rows = vec![primary];

        if show_details {
            let mut details = StatusRow::new(width);
            if !goal_in_primary && let Some(seconds) = goal_seconds {
                details.push_goal(seconds);
            }
            let saving = if self.state.journal.is_saved() {
                "Saved"
            } else {
                "In memory"
            };
            details.push(saving, Color::Grey);
            if model_in_details {
                let names = model_names(&model);
                let name = names
                    .iter()
                    .skip(usize::from(names.len() > 1))
                    .find(|name| name.width() <= details.remaining())
                    .or(names.last())
                    .copied()
                    .unwrap_or(model.as_str());
                details.push_clipped(name, Color::Cyan, 5);
            }
            if !branch_in_primary && let Some(branch) = &self.branch {
                branch.push_to(&mut details);
            }
            if let Some(name) = self.state.journal.name() {
                details.push_clipped(&name, Color::Cyan, 5);
            }
            if let Some(skill) = self.skill {
                details.push_clipped(&format!("Skill {skill}"), Color::Magenta, 7);
            }
            if !self.state.history.0.is_empty()
                && let Some(usage) = self.usage.as_ref()
                && let Some(summary) = usage_summary(usage)
            {
                let with_cache = usage
                    .cache_read_input_tokens
                    .zip(usage.input_tokens)
                    .and_then(|(read, input)| {
                        (input > 0 && read <= input).then(|| {
                            let percent = u128::from(read) * 100 / u128::from(input);
                            format!("{summary} ({percent}% cache)")
                        })
                    });
                if !with_cache.is_some_and(|text| details.push(&text, Color::Grey)) {
                    details.push(&summary, Color::Grey);
                }
            }
            details.push_clipped(self.workspace, Color::DarkCyan, 8);
            if !details.parts.is_empty() {
                rows.push(details);
            }
        }
        rows
    }
}

pub(super) fn checklist_rows(checklist: &Board, width: usize, limit: usize) -> Vec<StatusRow> {
    match checklist.visible_tasks(limit) {
        Ok(tasks) => tasks
            .into_iter()
            .map(|task| {
                let (status, color) = match task.status.as_str() {
                    "completed" => ("Done", Color::Green),
                    "in_progress" => ("Running", Color::Cyan),
                    _ => ("Pending", Color::Grey),
                };
                let mut row = StatusRow::new(width);
                row.push_clipped(status, color, 1);
                row.push_clipped(&task.title.replace(char::is_control, " "), Color::White, 1);
                row
            })
            .collect(),
        Err(_) => {
            let mut row = StatusRow::new(width);
            row.push_clipped("Task checklist unavailable", Color::Yellow, 1);
            vec![row]
        }
    }
}

pub(super) struct StatusRow {
    width: usize,
    used: usize,
    parts: Vec<(String, Color)>,
    links: Vec<(usize, String)>,
}

impl StatusRow {
    fn new(width: usize) -> Self {
        Self {
            width,
            used: 0,
            parts: Vec::new(),
            links: Vec::new(),
        }
    }

    fn separator_width(&self) -> usize {
        if self.parts.is_empty() {
            0
        } else {
            SEPARATOR.width()
        }
    }

    fn remaining(&self) -> usize {
        self.width
            .saturating_sub(self.used + self.separator_width())
    }

    fn push(&mut self, text: &str, color: Color) -> bool {
        self.push_in_color(text, theme::color(color))
    }

    fn push_permission(&mut self, mode: &str) {
        let color = theme::permission_mode_token(mode)
            .and_then(theme::custom_color)
            .unwrap_or_else(|| {
                theme::color(if matches!(mode, "full" | "auto") {
                    Color::Yellow
                } else {
                    Color::DarkCyan
                })
            });
        self.push_in_color(mode, color);
    }

    fn push_in_color(&mut self, text: &str, color: Color) -> bool {
        let width = text.width();
        if text.is_empty() || width > self.remaining() {
            return false;
        }
        self.used += self.separator_width() + width;
        self.parts.push((text.to_owned(), color));
        true
    }

    fn push_clipped(&mut self, text: &str, color: Color, min_width: usize) {
        let remaining = self.remaining();
        if remaining >= min_width {
            self.push(&clip_with_ellipsis(text, remaining), color);
        }
    }

    fn push_branch(&mut self, branch: &BranchIndicator, pr_url_template: Option<&str>) -> bool {
        match branch {
            BranchIndicator::Request(request) => self.push_request(request, pr_url_template),
            BranchIndicator::InstallGh => self.push("install gh for PR status", Color::Grey),
            BranchIndicator::LoginToGitHub => self.push("gh auth login for PR status", Color::Grey),
        }
    }

    fn push_goal(&mut self, seconds: u64) -> bool {
        goal_label(seconds, self.remaining()).is_some_and(|text| self.push(&text, Color::Magenta))
    }

    fn push_request(&mut self, status: &BranchStatus, pr_url_template: Option<&str>) -> bool {
        let fields = status.fields();
        let Some(number) = fields["number"].as_u64() else {
            return false;
        };
        let name = if fields["kind"] == "mr" {
            format!("MR !{number}")
        } else {
            format!("PR #{number}")
        };
        let (text, color) = match fields["review_state"].as_str() {
            Some("approved") => ("Approved", Color::Green),
            Some("pending") => ("Pending review", Color::Yellow),
            Some("changes_requested") => ("Changes requested", Color::Red),
            Some("draft") => ("Draft", Color::Grey),
            _ => ("", Color::Cyan),
        };
        let index = self.parts.len();
        if !self.push(&name, color) {
            return false;
        }
        if let Some(url) = status.display_url(pr_url_template) {
            self.links.push((index, url));
        }
        self.push(text, color);
        true
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        let mut links = self.links.iter().peekable();
        let show_links = !self.links.is_empty() && super::issue_links::request_links_enabled();
        for (index, (text, color)) in self.parts.iter().enumerate() {
            if index > 0 {
                label(out, SEPARATOR, Color::DarkGrey)?;
            }
            let link = links
                .next_if(|(part, _)| *part == index)
                .filter(|_| show_links);
            if let Some((_, url)) = link {
                write!(out, "\x1b]8;;{url}\x1b\\")?;
            }
            label_in_color(out, text, *color)?;
            if link.is_some() {
                write!(out, "\x1b]8;;\x1b\\")?;
            }
        }
        Ok(())
    }
}

pub(super) fn badge_rows(
    width: usize,
    limit: usize,
    links: &super::footer_links::Shared,
) -> Vec<StatusRow> {
    if limit == 0 || width == 0 {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let mut row = StatusRow::new(width);
    for badge in links.badges() {
        let text = clip_with_ellipsis(&badge.label, width);
        if text.width() > row.remaining() {
            rows.push(row);
            row = StatusRow::new(width);
        }
        let index = row.parts.len();
        if row.push(&text, Color::Cyan) {
            row.links.push((index, badge.url));
        }
    }
    if !row.parts.is_empty() {
        rows.push(row);
    }
    rows.drain(rows.len().saturating_sub(limit)..).collect()
}

pub(super) fn model_names(model: &str) -> Vec<&str> {
    let mut names = vec![model];
    let name = model.rsplit_once(" / ").map_or(model, |(_, name)| name);
    if name != model {
        names.push(name);
    }
    if let Some(short) = name
        .strip_prefix("claude-")
        .filter(|short| !short.is_empty())
    {
        names.push(short);
    }
    names
}

fn activity(state: &ConversationState) -> (&'static str, Color) {
    match state.history.1.as_ref() {
        Some(StopReason::ContextExceeded) => ("Context full", Color::Yellow),
        _ if state.history.0.is_empty() => ("Ready", Color::Grey),
        Some(StopReason::EndTurn) if state.report.is_some() => ("Complete", Color::Green),
        Some(StopReason::Interrupted) => ("Interrupted", Color::Yellow),
        Some(StopReason::MaxTokens) => ("Output limit", Color::Yellow),
        Some(StopReason::Refusal(_)) => ("Refused", Color::Yellow),
        Some(StopReason::Failed(_) | StopReason::Other(_)) => ("Failed", Color::Red),
        Some(StopReason::ToolUse) => ("Tools pending", Color::Yellow),
        Some(StopReason::EndTurn) => ("Incomplete", Color::Yellow),
        Some(StopReason::Continue) | None => ("Awaiting reply", Color::Cyan),
    }
}

pub(super) fn workspace(path: &Path) -> String {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let mut workspace = name.replace(char::is_control, " ");
    if let Ok(output) = crate::worktree::git(path)
        .args(super::status_command::BRANCH_QUERY)
        .output()
        && output.status.success()
    {
        let branch = String::from_utf8_lossy(&output.stdout);
        let branch = branch.trim().replace(char::is_control, " ");
        if !branch.is_empty() {
            workspace.push_str(" @ ");
            workspace.push_str(&branch);
        }
    }
    workspace
}

fn usage_summary(usage: &TokenUsage) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(input) = usage.input_tokens {
        parts.push(format!("{} in", token_count(input)));
    } else if let Some(read) = usage.cache_read_input_tokens {
        parts.push(format!("{} cache read", token_count(read)));
    } else if let Some(written) = usage.cache_write_input_tokens {
        parts.push(format!("{} cache written", token_count(written)));
    }
    if let Some(output) = usage.output_tokens {
        parts.push(format!("{} out", token_count(output)));
    }
    (!parts.is_empty()).then(|| format!("Last {}", parts.join(", ")))
}

fn token_count(tokens: u64) -> String {
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..999_950 => format!("{:.1}k", tokens as f64 / 1_000.0),
        _ => format!("{:.1}M", tokens as f64 / 1_000_000.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn context_meter_preserves_cost_and_fits_remaining_columns() {
        let mut input = json!({"context_window":{"used_percentage":90}, "cost":{
            "requests":1,"total_cost_usd":0.4,"total_input_tokens":24,"total_output_tokens":8
        }});
        let wide = metrics_row(100, &input, false).unwrap();
        let (label, warning) = wide.parts.last().unwrap();
        assert!(label.starts_with("Context ") && label.ends_with("90%"));
        assert_eq!(*warning, theme::color(Color::Red));
        let narrow = metrics_row(24, &input, true).unwrap();
        assert!(narrow.parts.iter().any(|(part, _)| part == "~$0.4000"));
        assert!(narrow.used <= 24);
        input["context_window"]["used_percentage"] = json!(101);
        assert!(
            !metrics_row(100, &input, false)
                .unwrap()
                .parts
                .iter()
                .any(|(s, _)| s.starts_with("Context"))
        );
    }

    #[test]
    fn routing_and_session_metrics_fit_the_footer() {
        let mut input = json!({"model":{"id":"auto"}});
        assert!(metrics_row(80, &input, false).is_none());
        assert_eq!(
            metrics_row(80, &input, true).unwrap().parts[0].0,
            "Jev · classifying…"
        );
        input["model"]["id"] = json!("claude-sonnet-5-5");
        input["routing"] = json!({"difficulty":"standard","duration_ms":128,"model":"claude-sonnet-5-5","fallback":false});
        input["cost"] = json!({"requests":2,"total_input_tokens":12345,"total_output_tokens":803,"total_cost_usd":0.03272,"total_api_duration_ms":3811,"unpriced":0});
        let line = |width, value: &serde_json::Value| {
            metrics_row(width, value, false).map_or_else(String::new, |row| {
                row.parts
                    .into_iter()
                    .map(|part| part.0)
                    .collect::<Vec<_>>()
                    .join(SEPARATOR)
            })
        };
        assert_eq!(
            line(100, &input),
            "Jev standard 128ms → claude-sonnet-5-5 · Σ 12.3k in 803 out · ~$0.0327 · API 3.8s"
        );
        assert!(line(40, &input).contains("↑12.3k ↓803"));
        input["model"]["id"] = json!("別のモデル\n");
        assert!(line(110, &input).contains("→ 別のモデル "));
        input["routing"]["fallback"] = json!(true);
        input["cost"]["unpriced"] = json!(1);
        assert!(line(110, &input).contains("Jev fallback"));
        assert!(line(110, &input).contains("~$0.0327+"));
        input["cost"]["total_cost_usd"] = json!(0);
        assert!(line(80, &input).contains("Cost n/a"));
        for width in 1..120 {
            let text = line(width, &input);
            assert!(text.width() <= width);
            assert!(!text.chars().any(char::is_control));
        }
    }

    #[test]
    fn goal_footer_chooses_the_elapsed_time_label_that_fits() {
        for (width, expected) in [(34, "Goal active · 1m 12s"), (10, "Goal 1:12")] {
            let row = working_row(width, Some(72), None).unwrap();
            assert_eq!(row.parts.as_slice(), &[(expected.into(), Color::Magenta)]);
            assert!(row.used <= width);
        }
        assert!(working_row(8, Some(72), None).is_none());
        assert!(working_row(80, None, None).is_none());
    }

    #[test]
    fn status_rows_fit_terminal_cells_with_long_unicode_names() {
        let state = ConversationState::new(None);
        let status = StatusLine {
            teammate: None,
            state: &state,
            verbose: false,
            model: "anthropic / モデル名の長い作業環境",
            fast_cooldown: None,
            ultrathink: false,
            permissions: "workspace-write",
            workspace: "作業ディレクトリ @ 長いブランチ名",
            skill: Some("a-long-selected-project-skill"),
            usage: None,
            goal_started_at: None,
            command: None,
            branch: None,
            pr_url_template: None,
            max_prose_width: None,
            time_format: &crate::wall_clock::TimeFormat::Auto,
            footer_links: None,
        };
        for width in 1..80 {
            let rows = status.rows(width, true);
            for row in rows {
                let plain = row
                    .parts
                    .iter()
                    .map(|(text, _)| text.as_str())
                    .collect::<Vec<_>>()
                    .join(SEPARATOR);
                assert!(plain.width() <= width, "{width}: {plain}");
            }
        }
        let rows = status.rows(39, true);
        assert!(
            rows[0]
                .parts
                .iter()
                .any(|(part, _)| part == "workspace-write")
        );
        assert!(rows[1].parts.iter().any(|(part, _)| part == "In memory"));
    }

    #[test]
    fn narrow_status_shortens_the_model_name_before_clipping_it() {
        let state = ConversationState::new(None);
        let line = |model, details| {
            let status = StatusLine {
                teammate: None,
                state: &state,
                verbose: false,
                model,
                fast_cooldown: None,
                ultrathink: false,
                permissions: "workspace-write",
                workspace: "fx @ master",
                skill: None,
                usage: None,
                goal_started_at: None,
                command: None,
                branch: None,
                pr_url_template: None,
                max_prose_width: None,
                time_format: &crate::wall_clock::TimeFormat::Auto,
                footer_links: None,
            };
            status
                .rows(39, details)
                .into_iter()
                .map(|row| {
                    row.parts
                        .into_iter()
                        .map(|(text, _)| text)
                        .collect::<Vec<_>>()
                        .join(SEPARATOR)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            line("anthropic / claude-sonnet-5-5", true)[0],
            "● Ready · workspace-write · sonnet-5-5"
        );
        let moved = line("anthropic / claude-sonnet-5-5-preview-2026", true);
        assert_eq!(moved[0], "● Ready · workspace-write");
        assert!(moved[1].starts_with("In memory · sonnet-5-5-preview-2026"));
        let complete = line("anthropic / claude-sonnet-5-5", true);
        assert!(complete.iter().all(|row| !row.contains("anthropic")));
        let clipped = line("anthropic / claude-sonnet-5-5-preview-2026", false);
        assert!(clipped[0].starts_with("● Ready · workspace-write · sonnet"));
        assert!(clipped[0].ends_with('…') && clipped[0].width() <= 39);
    }

    #[test]
    fn queued_prompts_show_the_next_one_and_how_to_take_it_back() {
        let parts = |row: StatusRow| -> Vec<String> {
            row.parts.into_iter().map(|(text, _)| text).collect()
        };
        assert!(queued_row(60, &[]).is_none());
        let queued = ["check the docs".to_owned(), "次の依頼".to_owned()];
        assert_eq!(
            parts(queued_row(60, &queued[..1]).unwrap()),
            ["Queued", "check the docs", "↑ edit"]
        );
        assert_eq!(
            parts(queued_row(34, &queued).unwrap()),
            ["2 queued", "check the docs", "↑ edit"]
        );
        let narrow = queued_row(24, &queued).unwrap();
        assert!(narrow.used <= 24);
        assert_eq!(parts(narrow)[0], "2 queued");
    }

    #[test]
    fn checklist_rows_show_status_and_clip_sanitized_titles() {
        let board = Board::default();
        board.restore(json!({"tasks":[
            {"subject":"Prepare release","status":"completed"},
            {"subject":"Check","activeForm":"Checking\u{1b}日本語の長い表示","status":"in_progress"},
            {"subject":"Publish","status":"pending"}
        ]}).as_object().unwrap().clone());
        assert!(checklist_rows(&board, 23, 2).is_empty());
        board.toggle_expanded();
        let rows = checklist_rows(&board, 23, 2);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].parts[0], ("Done".into(), Color::Green));
        assert_eq!(rows[1].parts[0], ("Running".into(), Color::Cyan));
        assert!(rows[1].parts[1].0.starts_with("Checking "));
        assert!(rows[1].parts[1].0.ends_with('…'));
        assert!(!rows[1].parts[1].0.chars().any(char::is_control));
        assert!(rows.iter().all(|row| row.used <= 23));
    }

    #[test]
    fn token_counts_change_unit_before_the_rounded_value_reaches_a_thousand() {
        assert_eq!(token_count(999_949), "999.9k");
        assert_eq!(token_count(999_950), "1.0M");
        assert_eq!(token_count(1_250_000), "1.2M");
    }

    #[test]
    fn a_tiny_cost_is_not_shown_as_zero_when_a_price_is_unknown() {
        let mut input = json!({"model":{"id":"sonnet"},"cost":{
            "requests":1,"total_input_tokens":3,"total_output_tokens":1,
            "total_cost_usd":0.00003,"unpriced":0}});
        let line = |input: &serde_json::Value| {
            let row = metrics_row(100, input, false).unwrap();
            row.parts.into_iter().map(|part| part.0).collect::<String>()
        };
        assert!(line(&input).contains("<$0.0001"));
        assert!(!line(&input).contains("<$0.0001+"));
        input["cost"]["unpriced"] = json!(1);
        assert!(line(&input).contains("<$0.0001+"));
    }

    #[test]
    fn the_footer_branch_belongs_to_the_working_directory() {
        let root = noa_code_tools::tempdir().unwrap();
        let output = crate::worktree::git(root.path())
            .args(["init", "-q", "-b", "fixture-branch"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(workspace(root.path()).ends_with(" @ fixture-branch"));
        assert!(
            crate::worktree::git(root.path())
                .get_envs()
                .any(|(name, value)| name == "GIT_DIR" && value.is_none())
        );
    }
}
