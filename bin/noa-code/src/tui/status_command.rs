use std::cell::RefCell;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noa_code_agent::{PromptCacheHistory, RecordedUsage, SessionTimer};
use noa_code_anthropic::{RateLimitTracker, RateLimits};
use noa_code_core::{FileLineChanges, TokenUsage};
use noa_code_tools::hooks::CommandHook;
use serde_json::{Value, json};
use tokio::{sync::oneshot, task::JoinHandle};
use unicode_width::UnicodeWidthStr;

use crate::background_sessions::pull_requests::BranchStatus;
use crate::{sessions::ConversationState, settings::DirectorySettings, usage_view::StatusCost};

#[derive(PartialEq, Eq)]
pub(crate) struct StatusCommand {
    command: CommandHook,
    padding: u16,
    refresh: Option<Duration>,
}

impl StatusCommand {
    pub(crate) fn from_config(value: &Value) -> Option<Self> {
        if value["type"] != "command" {
            return None;
        }
        Some(Self {
            command: CommandHook::from_config(
                &json!({"type":"command", "command":value["command"]}),
            )?,
            padding: value["padding"]
                .as_u64()
                .map_or(0, |padding| padding.min(u16::MAX.into()) as u16),
            refresh: value["refreshInterval"]
                .as_u64()
                .filter(|&seconds| seconds != 0)
                .map(Duration::from_secs),
        })
    }
}

pub(crate) struct Metadata {
    pub(crate) model: crate::context_view::Window,
    pub(crate) project_dir: PathBuf,
    pub(crate) session_id: String,
    pub(crate) generation: u64,
    pub(crate) prompt_id: Option<String>,
    pub(crate) provider: String,
    pub(crate) effort: String,
    pub(crate) fast: bool,
    pub(crate) thinking: bool,
    pub(crate) agent: Option<String>,
    pub(crate) pricing: crate::usage_view::Pricing,
    pub(crate) added_dirs: Vec<PathBuf>,
    pub(crate) output_style: String,
    pub(crate) cache_ttl: noa_code_anthropic::CacheTtl,
    pub(crate) rate_limits: Option<RateLimitTracker>,
}

#[derive(Clone)]
pub(crate) struct Worktree {
    pub(super) root: PathBuf,
    origin: PathBuf,
    original_branch: Option<String>,
}

pub(super) const BRANCH_QUERY: &[&str] = &["symbolic-ref", "--quiet", "--short", "HEAD"];

impl Worktree {
    pub(crate) async fn from_launch(root: PathBuf, origin: PathBuf) -> Self {
        let original_branch = git_output(&origin, BRANCH_QUERY)
            .await
            .map(|branch| branch.trim_end_matches('\n').to_owned());
        Self {
            root,
            origin,
            original_branch,
        }
    }
}

impl Metadata {
    pub(super) fn input(
        &self,
        cwd: &Path,
        state: &ConversationState,
        usage: Option<&TokenUsage>,
        native_worktree: Option<&Worktree>,
    ) -> Value {
        let cost = StatusCost::new(
            &self.pricing,
            &self.provider,
            &state.journal.recorded_usage(),
        );
        self.build_input(cwd, state, usage, native_worktree, &cost)
    }

    fn build_input(
        &self,
        cwd: &Path,
        state: &ConversationState,
        usage: Option<&TokenUsage>,
        native_worktree: Option<&Worktree>,
        cost: &StatusCost,
    ) -> Value {
        let mut value = json!({
            "cwd":cwd, "workspace":{"current_dir":cwd,"project_dir":self.project_dir,"added_dirs":self.added_dirs},
            "session_id":self.session_id, "version":env!("CARGO_PKG_VERSION"),
            "output_style":{"name":self.output_style},
            "cost":cost_fields(cost, state.journal.context().line_changes),
        });
        if let Some(route) = &state.route {
            value["routing"] = json!({
                "difficulty": route.difficulty,
                "fallback": route.fallback,
                "duration_ms": route.duration.as_millis(),
                "model": route.model,
            });
        }
        set_model(
            &mut value,
            &self.model.0,
            &self.effort,
            self.fast,
            self.thinking,
        );
        set_context(
            &mut value,
            &self.model,
            usage.or(state.journal.context().usage.as_ref()),
        );
        if let Some(path) = state.journal.path() {
            value["transcript_path"] = json!(path);
            if let Some(id) = crate::managed_sessions::id_from_transcript(path) {
                value["session_id"] = json!(id);
            }
        }
        if let Some(name) = state.journal.name() {
            value["session_name"] = json!(name);
        }
        if let Some(prompt_id) = &self.prompt_id {
            value["prompt_id"] = json!(prompt_id);
        }
        if let Some(agent) = &self.agent {
            value["agent"] = json!({"name": agent});
        }
        if let Some(worktree) = &state.journal.context().worktree {
            let name = worktree
                .name
                .as_deref()
                .or_else(|| worktree.root.file_name()?.to_str());
            value["workspace"]["project_dir"] = json!(worktree.origin);
            value["worktree"] =
                json!({"name":name, "path":worktree.root, "original_cwd":worktree.origin});
        } else if let Some(worktree) = native_worktree {
            let name = worktree.root.file_name().and_then(|name| name.to_str());
            value["workspace"]["project_dir"] = json!(worktree.origin);
            value["worktree"] =
                json!({"name":name, "path":worktree.root, "original_cwd":worktree.origin});
            if let Some(branch) = &worktree.original_branch {
                value["worktree"]["original_branch"] = json!(branch);
            }
        }
        if let Some(cache) = crate::usage_view::status_cache(
            &state.journal.context().prompt_cache,
            &self.provider,
            self.cache_ttl,
        ) {
            value["prompt_cache"] = cache;
        }
        value
    }
}

fn cost_fields(cost: &StatusCost, lines: FileLineChanges) -> Value {
    let mut value = cost.value();
    set_lines(&mut value, lines);
    value
}

fn set_lines(cost: &mut Value, lines: FileLineChanges) {
    cost["total_lines_added"] = json!(lines.added);
    cost["total_lines_removed"] = json!(lines.removed);
}

fn rate_limit_fields(limits: RateLimits, now: u64) -> Option<Value> {
    let fields: serde_json::Map<_, _> = [
        ("five_hour", limits.five_hour),
        ("seven_day", limits.seven_day),
        ("spend_limit", limits.spend_limit),
    ]
    .into_iter()
    .filter_map(|(name, window)| {
        let window = window.filter(|window| window.resets_at > now)?;
        let mut value =
            json!({"used_percentage": window.used_percentage, "resets_at": window.resets_at});
        if name == "spend_limit"
            && let Some(details) = limits.spend_details
        {
            value["used_usd"] = json!(details.used_usd);
            value["limit_usd"] = json!(details.limit_usd);
            value["period"] = json!(details.period);
        }
        Some((name.to_owned(), value))
    })
    .collect();
    (!fields.is_empty()).then_some(Value::Object(fields))
}

fn set_model(value: &mut Value, model: &str, effort: &str, fast: bool, thinking: bool) {
    value["model"] = json!({"id":model,"display_name":model});
    value["fast_mode"] = json!(fast);
    value["thinking"] = json!({"enabled":thinking});
    if !effort.is_empty() && effort != "default" {
        value["effort"] = json!({"level":effort});
    } else if let Some(fields) = value.as_object_mut() {
        fields.remove("effort");
    }
}

fn set_context(
    value: &mut Value,
    window: &crate::context_view::Window,
    usage: Option<&TokenUsage>,
) {
    let (_, maximum, compact) = window;
    let input = usage.and_then(|usage| usage.input_tokens).unwrap_or(0);
    let output = usage.and_then(|usage| usage.output_tokens).unwrap_or(0);
    let denominator = compact
        .filter(|&limit| limit > 0)
        .unwrap_or(i64::from(*maximum));
    let used = usage.and_then(|usage| usage.input_tokens).map(|input| {
        (input as f64 * 100.0 / denominator.max(1) as f64)
            .round()
            .min(100.0) as u32
    });
    let current = usage.map(|usage| {
        let [fresh, output, read, write] = crate::usage_view::counts(usage);
        json!({"input_tokens":fresh,"output_tokens":output,"cache_creation_input_tokens":write,"cache_read_input_tokens":read})
    });
    value["context_window"] = json!({
        "total_input_tokens":input,"total_output_tokens":output,
        "context_window_size":maximum,"used_percentage":used,"remaining_percentage":used.map(|used| 100 - used),
        "current_usage":current
    });
    value["exceeds_200k_tokens"] = json!(input.saturating_add(output) > 200_000);
}

#[derive(Clone)]
pub(crate) struct Live {
    inner: Arc<Mutex<LiveInput>>,
    usage_recorder: noa_code_agent::UsageRecorder,
    transcript: Option<Arc<Path>>,
    pub(super) session_summary: Arc<super::SessionSummary>,
    pub(super) native_worktree: Option<Arc<Path>>,
    pub(super) timer: Option<SessionTimer>,
    pub(super) rate_limits: Option<RateLimitTracker>,
}

struct LiveInput {
    value: Value,
    window: crate::context_view::Window,
    usage: Option<TokenUsage>,
    provider: String,
    pricing: crate::usage_view::Pricing,
    recorded_usage: Vec<RecordedUsage>,
    cost: StatusCost,
    line_changes: Arc<Mutex<FileLineChanges>>,
    cache: PromptCacheHistory,
    cache_ttl: noa_code_anthropic::CacheTtl,
    pending: Option<RecordedUsage>,
}

impl LiveInput {
    fn update_cache(&mut self) {
        if let Some(cache) =
            crate::usage_view::status_cache(&self.cache, &self.provider, self.cache_ttl)
        {
            self.value["prompt_cache"] = cache;
        }
    }
}

impl Live {
    pub(super) fn new(
        metadata: &Metadata,
        cwd: &Path,
        state: &ConversationState,
        session_summary: super::SessionSummary,
        usage: Option<TokenUsage>,
        worktree: Option<&Worktree>,
    ) -> Self {
        let cost = StatusCost::new(
            &metadata.pricing,
            &metadata.provider,
            &state.journal.context().recorded_usage,
        );
        let inner = Arc::new(Mutex::new(LiveInput {
            value: metadata.build_input(cwd, state, usage.as_ref(), worktree, &cost),
            window: metadata.model.clone(),
            usage: usage.or_else(|| state.journal.context().usage.clone()),
            provider: metadata.provider.clone(),
            pricing: metadata.pricing.clone(),
            recorded_usage: state.journal.context().recorded_usage.clone(),
            cost,
            line_changes: state.journal.live_line_changes(),
            cache: state.journal.context().prompt_cache.clone(),
            cache_ttl: metadata.cache_ttl,
            pending: None,
        }));
        Self {
            inner,
            usage_recorder: state.journal.usage_recorder(),
            transcript: state.journal.path().map(Arc::from),
            session_summary: Arc::new(session_summary),
            native_worktree: worktree.map(|worktree| Arc::from(worktree.root.as_path())),
            timer: state.journal.session_timer(),
            rate_limits: metadata.rate_limits.clone(),
        }
    }

    pub(super) fn input(&self, directories: &DirectorySettings) -> Value {
        let live = self.inner.lock().expect("working status line");
        let mut value = live.value.clone();
        let mut cost = live.cost.clone();
        for usage in self.usage_recorder.recorded_usage() {
            cost.record(&live.pricing, &live.provider, &usage);
        }
        value["cost"] = cost_fields(
            &cost,
            *live.line_changes.lock().expect("session line changes"),
        );
        if let Some(id) = directories.last_user_prompt_id() {
            value["prompt_id"] = json!(id);
        }
        value
    }

    pub(crate) fn model(
        &self,
        window: crate::context_view::Window,
        effort: &str,
        fast: bool,
        thinking: bool,
    ) {
        let mut live = self.inner.lock().expect("working status line");
        let usage = live.usage.clone();
        set_model(&mut live.value, &window.0, effort, fast, thinking);
        set_context(&mut live.value, &window, usage.as_ref());
        live.window = window;
    }

    pub(crate) fn request(&self, usage: &RecordedUsage) {
        let mut live = self.inner.lock().expect("working status line");
        let LiveInput {
            pricing,
            provider,
            cost,
            pending,
            recorded_usage,
            ..
        } = &mut *live;
        cost.record(pricing, provider, usage);
        if *usage != RecordedUsage::default() {
            recorded_usage.push(usage.clone());
        }
        *pending = Some(usage.clone());
    }

    pub(super) fn usage_report(&self) -> crate::usage_view::WorkingUsage {
        let live = self.inner.lock().expect("working status line");
        let mut usage = live.recorded_usage.clone();
        usage.extend(self.usage_recorder.recorded_usage());
        crate::usage_view::WorkingUsage {
            provider: live.provider.clone(),
            transcript: self.transcript.as_deref().map(Path::to_owned),
            usage,
            cache: live.cache.clone(),
            cache_ttl: live.cache_ttl,
            pricing: live.pricing.clone(),
        }
    }

    pub(crate) fn assistant(&self, compacted_on_server: bool) {
        let mut live = self.inner.lock().expect("working status line");
        let LiveInput {
            window,
            usage,
            cache,
            value,
            pending,
            ..
        } = &mut *live;
        if let Some(reply) = pending.take() {
            *usage = (reply.tokens != TokenUsage::default()).then(|| reply.tokens.clone());
            set_context(value, window, usage.as_ref());
            cache.record(&reply, compacted_on_server);
            live.update_cache();
        }
    }

    pub(crate) fn clear_context(&self) {
        let mut live = self.inner.lock().expect("working status line");
        let LiveInput {
            window,
            usage,
            value,
            cache,
            pending,
            ..
        } = &mut *live;
        *usage = None;
        *pending = None;
        cache.awaiting_rebuild = true;
        set_context(value, window, None);
        live.update_cache();
    }
}

async fn git_output(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(1),
        tokio::process::Command::from(crate::worktree::git(cwd))
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    output.status.success().then_some(())?;
    String::from_utf8(output.stdout).ok()
}

fn repository_identity(remote: &str) -> Option<Value> {
    let (host, path) = crate::worktree::remote_host_and_path(remote)?;
    let path = path.trim_matches('/');
    let (owner, name) = path.rsplit_once('/')?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    let valid = |part: &str| !matches!(part, "" | "." | "..") && !part.contains(['?', '#', '\\']);
    (owner.split('/').all(valid) && valid(name))
        .then(|| json!({"host":host,"owner":owner,"name":name}))
}

fn linked_worktree(git_dirs: &str) -> Option<&str> {
    let (dir, common) = git_dirs.strip_suffix('\n')?.split_once('\n')?;
    let name = Path::new(dir)
        .strip_prefix(Path::new(common).join("worktrees"))
        .ok()?;
    (name.components().count() == 1).then_some(name.to_str()?)
}

async fn add_git_workspace(input: &mut Value, cwd: &Path, native_worktree: Option<&Path>) {
    let (remote, dirs, branch) = tokio::join!(
        git_output(
            cwd,
            &[
                "config",
                "--local",
                "--no-includes",
                "--null",
                "--get-all",
                "remote.origin.url"
            ]
        ),
        git_output(
            cwd,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--absolute-git-dir",
                "--git-common-dir"
            ]
        ),
        async { git_output(native_worktree?, BRANCH_QUERY).await },
    );
    if let Some(repo) = remote
        .as_deref()
        .and_then(|text| repository_identity(text.split('\0').next()?))
    {
        input["workspace"]["repo"] = repo;
    }
    if let Some(name) = dirs.as_deref().and_then(linked_worktree) {
        input["workspace"]["git_worktree"] = json!(name);
    }
    if let Some(branch) = branch {
        input["worktree"]["branch"] = json!(branch.trim_end_matches('\n'));
    }
}

pub(super) struct Frame<'a> {
    pub(super) runner: &'a RefCell<Runner>,
    pub(super) directories: &'a DirectorySettings,
    pub(super) cwd: &'a Path,
    pub(super) input: Value,
    pub(super) permission_mode: &'static str,
    pub(super) native_worktree: Option<&'a Path>,
    pub(super) timer: Option<SessionTimer>,
    pub(super) rate_limits: Option<&'a RateLimitTracker>,
}

#[derive(Default)]
pub(super) struct Runner {
    last: Option<Request>,
    pending: Option<Running>,
    next_run: Option<Instant>,
    lines: Vec<String>,
}

#[derive(PartialEq, Eq)]
struct Request {
    config: Arc<StatusCommand>,
    cwd: PathBuf,
    input: Value,
    size: (u16, u16),
    permission_mode: &'static str,
    warm: bool,
    rate_limits: Option<Value>,
    pull_request: Option<BranchStatus>,
}

struct Running {
    task: JoinHandle<()>,
    output: oneshot::Receiver<String>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Frame<'_> {
    pub(super) fn tick(&self, size: (u16, u16), pull_request: Option<BranchStatus>) -> bool {
        let mut runner = self.runner.borrow_mut();
        let Some(config) = self.directories.status_command() else {
            let visible = !runner.lines.is_empty();
            *runner = Runner::default();
            return visible;
        };
        let now = Instant::now();
        let epoch = std::time::UNIX_EPOCH.elapsed().ok();
        let rate_limits = self
            .rate_limits
            .zip(epoch)
            .and_then(|(tracker, epoch)| rate_limit_fields(tracker.snapshot(), epoch.as_secs()));
        let cache = &self.input["prompt_cache"];
        let warm = cache["warm"] == true
            && cache["expires_at"]
                .as_u64()
                .is_some_and(|expires| epoch.is_some_and(|elapsed| elapsed.as_secs() < expires));
        let changed = runner.last.as_ref().is_none_or(|last| {
            last.config != config
                || last.input != self.input
                || last.size != size
                || last.cwd != self.cwd
                || last.permission_mode != self.permission_mode
                || last.warm != warm
                || last.rate_limits != rate_limits
                || last.pull_request != pull_request
        });
        let mut redraw = false;
        if changed {
            let new_command = runner
                .last
                .as_ref()
                .is_none_or(|last| last.config != config);
            if new_command
                || runner
                    .last
                    .as_ref()
                    .is_some_and(|last| last.input["session_id"] != self.input["session_id"])
            {
                redraw = !runner.lines.is_empty();
                runner.lines.clear();
            }
            runner.pending = None;
            runner.next_run = Some(if new_command {
                now
            } else {
                now + Duration::from_millis(300)
            });
            runner.last = Some(Request {
                config,
                cwd: self.cwd.to_owned(),
                input: self.input.clone(),
                size,
                permission_mode: self.permission_mode,
                warm,
                rate_limits,
                pull_request,
            });
        }
        if runner.next_run.is_some_and(|at| now >= at) {
            let request = runner.last.as_ref().expect("scheduled status command");
            let refresh = request.config.refresh;
            let (send, output) = oneshot::channel();
            let task = tokio::spawn({
                let command = request.config.clone();
                let cwd = request.cwd.clone();
                let native_worktree = self.native_worktree.map(Path::to_owned);
                let timer = self.timer;
                let mut input = request.input.clone();
                if let Some(cache) = input.get_mut("prompt_cache") {
                    cache["warm"] = json!(request.warm);
                }
                if let Some(limits) = &request.rate_limits {
                    input["rate_limits"] = limits.clone();
                }
                let pull_request = request.pull_request.clone();
                async move {
                    add_git_workspace(&mut input, &cwd, native_worktree.as_deref()).await;
                    if let Some(pull_request) = pull_request
                        && let Some(fields) = pull_request.for_directory(&cwd).await
                    {
                        input["pr"] = fields;
                    }
                    input["cost"]["total_duration_ms"] =
                        json!(timer.map_or(0, SessionTimer::elapsed_ms));
                    let text = command
                        .command
                        .status_line(&cwd, input.to_string().as_bytes(), size)
                        .await
                        .unwrap_or_default();
                    let _ = send.send(text);
                }
            });
            runner.pending = Some(Running { task, output });
            runner.next_run = refresh.and_then(|interval| now.checked_add(interval));
        }
        let Some(pending) = &mut runner.pending else {
            return redraw;
        };
        let text = match pending.output.try_recv() {
            Ok(text) => text,
            Err(oneshot::error::TryRecvError::Empty) => return redraw,
            Err(oneshot::error::TryRecvError::Closed) => String::new(),
        };
        runner.pending = None;
        let lines = text
            .lines()
            .filter(|line| !super::safe_line(line).trim().is_empty())
            .take(20)
            .map(str::to_owned)
            .collect();
        let changed = lines != runner.lines;
        runner.lines = lines;
        redraw || changed
    }

    pub(super) fn rows(&self, width: usize, limit: usize) -> Vec<StatusText> {
        let runner = self.runner.borrow();
        let padding = runner
            .last
            .as_ref()
            .map_or(0, |request| request.config.padding as usize);
        runner
            .lines
            .iter()
            .filter_map(|line| {
                StatusText::new(
                    line,
                    width,
                    padding,
                    std::env::var_os("NO_COLOR").is_none(),
                    std::env::var_os("FORCE_HYPERLINK").as_deref()
                        != Some(std::ffi::OsStr::new("0")),
                )
            })
            .take(limit)
            .collect()
    }
}

pub(super) struct StatusText(String);

enum Decoration {
    Color(String),
    Link(Option<String>),
}

const END_LINK: &str = "\x1b]8;;\x1b\\";

impl StatusText {
    fn new(
        line: &str,
        width: usize,
        padding: usize,
        color: bool,
        hyperlinks: bool,
    ) -> Option<Self> {
        let width = width.saturating_sub(padding.saturating_mul(2));
        if width == 0 {
            return None;
        }
        let mut chars = line.chars().peekable();
        let mut decorations = Vec::new();
        let mut plain = String::new();
        while let Some(ch) = chars.next() {
            match ch {
                '\x1b' => match chars.next() {
                    Some('[') => {
                        let parameters: String =
                            std::iter::from_fn(|| chars.next_if(|c| !matches!(c, '@'..='~')))
                                .collect();
                        if chars.next() == Some('m')
                            && color
                            && parameters
                                .bytes()
                                .all(|byte| byte.is_ascii_digit() || matches!(byte, b';' | b':'))
                        {
                            decorations.push((plain.len(), Decoration::Color(parameters)));
                        }
                    }
                    Some(']') => {
                        let mut sequence = String::new();
                        while let Some(ch) = chars.next() {
                            if ch == '\x07' || ch == '\x1b' && chars.next_if_eq(&'\\').is_some() {
                                if hyperlinks
                                    && let Some((_, url)) = sequence
                                        .strip_prefix("8;")
                                        .and_then(|value: &str| value.split_once(';'))
                                {
                                    decorations
                                        .push((plain.len(), Decoration::Link(link_url(url))));
                                }
                                break;
                            }
                            sequence.push(ch);
                        }
                    }
                    Some('P' | 'X' | '^' | '_') => {
                        while let Some(ch) = chars.next() {
                            if ch == '\x07' || ch == '\x1b' && chars.next_if_eq(&'\\').is_some() {
                                break;
                            }
                        }
                    }
                    _ => {}
                },
                '\t' => plain.push(' '),
                ch if !ch.is_control() => plain.push(ch),
                _ => {}
            }
        }
        if plain.trim().is_empty() {
            return None;
        }
        let clipped = super::clip_with_ellipsis(&plain, width);
        let (prefix, end) = if plain.width() > width {
            (clipped.strip_suffix('…').unwrap_or(&clipped), "…")
        } else {
            (clipped.as_str(), "")
        };
        let mut text = " ".repeat(padding);
        let mut start = 0;
        let mut styled = false;
        let mut linked = false;
        for (offset, decoration) in decorations
            .into_iter()
            .take_while(|(offset, _)| *offset <= prefix.len())
        {
            text.push_str(&prefix[start..offset]);
            start = offset;
            match decoration {
                Decoration::Color(parameters) => {
                    let _ = write!(text, "\x1b[{parameters}m");
                    styled = true;
                }
                Decoration::Link(url) => {
                    if linked {
                        text.push_str(END_LINK);
                    }
                    linked = url.is_some() && offset < prefix.len();
                    if let Some(url) = url.filter(|_| linked) {
                        let _ = write!(text, "\x1b]8;;{url}\x1b\\");
                    }
                }
            }
        }
        text.push_str(&prefix[start..]);
        if linked {
            text.push_str(END_LINK);
        }
        text.push_str(end);
        if styled {
            text.push_str("\x1b[0m");
        }
        Some(Self(text))
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(self.0.as_bytes())
    }
}

fn link_url(raw: &str) -> Option<String> {
    if raw.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    matches!(url.scheme(), "http" | "https" | "file").then(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn working_status_tracks_completed_replies_file_edits_and_compaction() {
        use noa_code_agent::MessageLog;
        use noa_code_core::ToolContext;
        use noa_code_tools::{PermissionMode, ProtectedPaths, default_tools};

        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let mut state = ConversationState::new(None);
        let directories = DirectorySettings::default();
        let model = "claude-sonnet-5-5";
        state.route = Some(crate::routing::Route {
            difficulty: Some("standard"),
            duration: Duration::from_millis(128),
            fallback: false,
            model: model.into(),
        });
        let status = Live::new(
            &Metadata {
                model: (model.into(), 200_000, Some(100_000)),
                project_dir: cwd.into(),
                session_id: "session".into(),
                generation: 0,
                prompt_id: None,
                provider: "anthropic".into(),
                effort: "high".into(),
                fast: false,
                thinking: true,
                agent: None,
                pricing: Default::default(),
                added_dirs: Vec::new(),
                output_style: "default".into(),
                cache_ttl: noa_code_anthropic::CacheTtl::OneHour,
                rate_limits: None,
            },
            cwd,
            &state,
            super::super::SessionSummary::new(&state, true),
            None,
            None,
        );
        let usage = RecordedUsage {
            model: Some(model.into()),
            tokens: TokenUsage {
                input_tokens: Some(10_000),
                output_tokens: Some(1_000),
                cache_write_input_tokens: Some(2_000),
                ..TokenUsage::default()
            },
            api_duration_ms: Some(300),
            ..RecordedUsage::default()
        };
        status.request(&usage);
        assert!(status.input(&directories)["context_window"]["current_usage"].is_null());
        status.assistant(false);
        let updated = status.input(&directories);
        assert_eq!(
            updated["routing"],
            json!({"difficulty":"standard","duration_ms":128,"fallback":false,"model":model})
        );
        assert_eq!(updated["cost"]["total_input_tokens"], 10_000);
        assert_eq!(updated["cost"]["total_output_tokens"], 1_000);
        assert_eq!(updated["cost"]["total_cost_usd"], 0.031);
        assert_eq!(updated["cost"]["unpriced"], 0);
        assert_eq!(updated["context_window"]["total_input_tokens"], 10_000);
        assert_eq!(updated["context_window"]["context_window_size"], 200_000);
        assert_eq!(updated["context_window"]["used_percentage"], 10);
        assert_eq!(updated["cost"]["total_api_duration_ms"], 300);
        assert_eq!(updated["prompt_cache"]["requests"], 1);

        std::fs::write(cwd.join("fixture.txt"), "keep\nold\n").unwrap();
        let edit = default_tools(PermissionMode::Full, |_| false, ProtectedPaths::default())
            .into_iter()
            .find(|tool| tool.spec().name == "edit")
            .unwrap();
        let output = edit
            .run(
                json!({"path":"fixture.txt","old":"old\n","new":"replacement\nextra\n"}),
                &ToolContext {
                    cwd: cwd.to_owned(),
                },
            )
            .await;
        assert!(!output.is_error, "{}", output.content);
        state.journal.record_tool_result(0, &output).unwrap();
        let edited = status.input(&directories);
        assert_eq!(edited["cost"]["total_lines_added"], 2);
        assert_eq!(edited["cost"]["total_lines_removed"], 1);
        status.clear_context();
        assert!(status.input(&directories)["context_window"]["current_usage"].is_null());
        status.request(&usage);
        status.assistant(false);
        let rebuilt = status.input(&directories);
        assert_eq!(rebuilt["cost"]["total_api_duration_ms"], 600);
        assert_eq!(rebuilt["cost"]["requests"], 2);
        assert_eq!(rebuilt["cost"]["total_input_tokens"], 20_000);
        assert_eq!(rebuilt["cost"]["total_output_tokens"], 2_000);
        assert_eq!(rebuilt["cost"]["total_cost_usd"], 0.062);
        assert_eq!(rebuilt["cost"]["total_lines_added"], 2);
        assert_eq!(rebuilt["cost"]["total_lines_removed"], 1);
        assert_eq!(rebuilt["prompt_cache"]["requests"], 2);
        let background_usage = RecordedUsage {
            tokens: TokenUsage {
                input_tokens: Some(20),
                output_tokens: Some(3),
                ..TokenUsage::default()
            },
            ..RecordedUsage::default()
        };
        state
            .journal
            .usage_recorder()
            .record(background_usage.clone())
            .unwrap();
        let report = status.usage_report();
        assert_eq!(report.usage, [usage.clone(), usage, background_usage]);
        assert!(report.report("usage").contains("16020 input, 2003 output"));
        let live = status.input(&directories);
        assert_eq!(live["cost"]["requests"], 3);
        assert_eq!(live["cost"]["total_input_tokens"], 20_020);
        assert_eq!(live["cost"]["total_output_tokens"], 2_003);
        assert_eq!(live["cost"]["total_lines_added"], 2);
    }

    #[test]
    fn rate_limit_fields_drop_each_window_at_its_reset_time() {
        let window = |used_percentage, resets_at| {
            Some(noa_code_anthropic::RateLimitWindow {
                used_percentage,
                resets_at,
            })
        };
        let limits = RateLimits {
            five_hour: window(15.25, 100),
            seven_day: window(38.0, 200),
            spend_limit: window(102.0, 150),
            spend_details: Some(noa_code_anthropic::SpendLimitDetails {
                used_usd: 510.0,
                limit_usd: 500.0,
                period: "monthly",
            }),
        };
        assert_eq!(rate_limit_fields(RateLimits::default(), 10), None);
        assert_eq!(
            rate_limit_fields(limits, 99),
            Some(json!({
                "five_hour": {"used_percentage": 15.25, "resets_at": 100},
                "seven_day": {"used_percentage": 38.0, "resets_at": 200},
                "spend_limit": {"used_percentage": 102.0, "resets_at": 150,
                    "used_usd": 510.0, "limit_usd": 500.0, "period": "monthly"}
            }))
        );
        assert_eq!(
            rate_limit_fields(limits, 150),
            Some(json!({"seven_day": {"used_percentage": 38.0, "resets_at": 200}}))
        );
        assert_eq!(rate_limit_fields(limits, 200), None);
    }

    #[test]
    fn blank_status_lines_do_not_use_up_the_row_limit() {
        let runner = RefCell::new(Runner {
            lines: vec![String::new(), " ".into(), "main".into()],
            ..Runner::default()
        });
        let command = Frame {
            runner: &runner,
            directories: &DirectorySettings::default(),
            cwd: Path::new("/"),
            input: Value::Null,
            permission_mode: "workspace-write",
            native_worktree: None,
            timer: None,
            rate_limits: None,
        };
        let rows = command.rows(40, 1);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].0.contains("main"));
    }

    #[test]
    fn status_text_preserves_sgr_and_drops_other_terminal_controls() {
        let line = "\x1b]0;ignored\x07\x1b[31m色彩文字\x1b[2J ok";
        let styled = StatusText::new(line, 7, 1, true, true).unwrap();
        assert_eq!(styled.0, " \x1b[31m色彩…\x1b[0m");
        let plain = StatusText::new(line, 7, 1, false, false).unwrap();
        assert_eq!(plain.0, " 色彩…");
    }

    #[test]
    fn status_text_closes_clipped_hyperlinks_and_strips_invalid_sequences() {
        let line = "\x1b]8;id=repo;https://example.test/repo\x07色彩文字\x1b]8;;\x1b\\ done";
        let row = StatusText::new(line, 7, 1, false, true).unwrap();
        assert_eq!(
            row.0,
            " \x1b]8;;https://example.test/repo\x1b\\色彩\x1b]8;;\x1b\\…"
        );
        let without_links = StatusText::new(line, 7, 1, false, false).unwrap();
        assert_eq!(without_links.0, " 色彩…");
        let unsafe_link = StatusText::new(
            "\x1b]8;;javascript:ignored\x07text\x1b]8;;https://example.test",
            80,
            0,
            false,
            true,
        )
        .unwrap();
        assert_eq!(unsafe_link.0, "text");
    }
}
