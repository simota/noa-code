use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use noa_code_agent::RecordedUsage;
use noa_code_anthropic::AnthropicClient;
use noa_code_core::{ModelError, TokenUsage, Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use noa_code_tools::{Approval, PermissionRules, WebTool};
use reqwest::Url;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::providers::{Api, Backend};
use crate::settings::Settings;

pub const TOOLS: [WebTool; 2] = [WebTool::Search, WebTool::Fetch];
pub(crate) const SEARCH_CAP_ENV: &str = "CLAUDE_CODE_MAX_WEB_SEARCHES_PER_SESSION";
pub(crate) const SEARCH_REFILL_ENV: &str = "CLAUDE_CODE_WEB_SEARCH_REFILLS_PER_HOUR";
const SEARCH_CREDIT: u128 = Duration::from_secs(3600).as_nanos();
const MAX_WEB_FETCH_OFFSET: u64 = 9_007_199_254_740_991;

tokio::task_local! {
    static ACTIVE_SEARCH_LIMIT: Option<SearchLimit>;
}

#[derive(Clone)]
pub(crate) struct SearchLimit {
    capacity: u128,
    refills_per_hour: u128,
    per_turn: bool,
    balance: Arc<Mutex<SearchBalance>>,
}

struct SearchBalance {
    credit: u128,
    updated: Instant,
}

impl SearchLimit {
    pub(crate) fn new(interactive: bool, cap: Option<u64>, refill: Option<u64>) -> Self {
        let capacity = u128::from(cap.filter(|cap| *cap > 0).unwrap_or(200)) * SEARCH_CREDIT;
        Self {
            capacity,
            refills_per_hour: u128::from(refill.unwrap_or(if interactive { 100 } else { 0 })),
            per_turn: !interactive,
            balance: Arc::new(Mutex::new(SearchBalance::new(capacity))),
        }
    }

    pub(crate) fn start_turn(&mut self) {
        if self.per_turn {
            self.clear();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.balance = Arc::new(Mutex::new(SearchBalance::new(self.capacity)));
    }

    fn take(&self, now: Instant) -> bool {
        let mut balance = self.balance.lock().expect("WebSearch limit");
        if now > balance.updated {
            let refill = (now - balance.updated)
                .as_nanos()
                .saturating_mul(self.refills_per_hour);
            balance.credit = balance.credit.saturating_add(refill).min(self.capacity);
            balance.updated = now;
        }
        if balance.credit < SEARCH_CREDIT {
            return false;
        }
        balance.credit -= SEARCH_CREDIT;
        true
    }
}

impl SearchBalance {
    fn new(capacity: u128) -> Self {
        Self {
            credit: capacity,
            updated: Instant::now(),
        }
    }
}

pub(crate) fn with_search_limit<F: Future>(
    limit: Option<SearchLimit>,
    future: F,
) -> impl Future<Output = F::Output> {
    ACTIVE_SEARCH_LIMIT.scope(limit, future)
}

pub(crate) fn active_search_limit() -> Option<SearchLimit> {
    ACTIVE_SEARCH_LIMIT.try_with(Clone::clone).ok().flatten()
}

pub(crate) fn client(
    api: Api,
    settings: &Settings,
    session: Arc<RwLock<(String, String)>>,
) -> Arc<AnthropicClient> {
    let search_model = settings
        .request_model(
            Backend::Anthropic,
            &session.read().expect("session model selection").0,
            false,
        )
        .into_owned();
    let timing = settings.web_fetch_timing();
    let settings = settings.clone();
    Arc::new(
        api.clone()
            .anthropic_client_for(search_model)
            .with_web_fetch_timing(timing)
            .with_web_fetch_client(move || {
                let model = settings
                    .web_fetch_model(&session.read().expect("session model selection").0)
                    .map_err(ModelError::Protocol)?;
                Ok(api.clone().anthropic_client_for(model))
            }),
    )
}

pub fn spec(kind: WebTool) -> ToolSpec {
    let (description, input_schema) = match kind {
        WebTool::Search => (
            "Search the public web for current information. Returns result titles and URLs; cite the URLs you use in your answer.",
            json!({
                "type":"object",
                "properties":{
                    "query":{"type":"string", "minLength":1},
                    "allowed_domains":{"type":"array", "items":{"type":"string"}, "description":"Return results only from these domains. Cannot be combined with blocked_domains."},
                    "blocked_domains":{"type":"array", "items":{"type":"string"}, "description":"Exclude results from these domains. Cannot be combined with allowed_domains."},
                },
                "required":["query"], "additionalProperties":false,
            }),
        ),
        WebTool::Fetch => (
            "Read a public web page or PDF and answer a question about its contents. Use a URL from the user or WebSearch and cite it in your answer.",
            json!({
                "type":"object",
                "properties":{
                    "url":{"type":"string", "minLength":1},
                    "prompt":{"type":"string", "minLength":1, "description":"Question to answer from the page."},
                    "offset":{"type":"integer","minimum":0,"maximum":MAX_WEB_FETCH_OFFSET,"description":"Character position to start from in a long text page. Pass the nextOffset value from the previous result to continue. PDFs accept only 0."},
                },
                "required":["url","prompt"], "additionalProperties":false,
            }),
        ),
    };
    ToolSpec {
        name: kind.name().into(),
        description: description.into(),
        input_schema,
    }
}

pub struct Web {
    pub kind: WebTool,
    pub(crate) client: WebClient,
    pub rules: Arc<PermissionRules>,
    pub approve: Approval,
    pub(crate) search_limit: SearchLimit,
    pub(crate) background: crate::background_tasks::Tasks,
}

#[derive(Clone)]
pub(crate) enum WebClient {
    Session(Arc<AnthropicClient>),
    Standalone(Arc<StandaloneClient>),
}

pub(crate) struct StandaloneClient {
    settings: Settings,
    connected: OnceCell<Arc<AnthropicClient>>,
}

impl WebClient {
    pub(crate) fn standalone(settings: Settings) -> Self {
        Self::Standalone(Arc::new(StandaloneClient {
            settings,
            connected: OnceCell::new(),
        }))
    }

    fn search_available(&self) -> bool {
        match self {
            Self::Session(client) => client.web_search_available(),
            Self::Standalone(client) => client.connected.get().map_or_else(
                || crate::providers::configured_web_search_available(&client.settings),
                |connected| connected.web_search_available(),
            ),
        }
    }

    async fn connected(&self) -> Result<&AnthropicClient, String> {
        match self {
            Self::Session(client) => Ok(client),
            Self::Standalone(config) => config
                .connected
                .get_or_try_init(|| async {
                    let backend = Backend::Anthropic;
                    let settings = &config.settings;
                    let mut api = backend.api_for(Some(settings))?;
                    backend.configure_request(&mut api, settings);
                    let model = backend
                        .automatic_model(settings.model_with_restriction(|_, _| {})?, None)?;
                    let session = Arc::new(RwLock::new((model, String::new())));
                    Ok(client(api, settings, session))
                })
                .await
                .map(Arc::as_ref),
        }
    }
}

impl Web {
    fn record_web_usage(
        &self,
        model: &str,
        tokens: TokenUsage,
        duration: Duration,
    ) -> Result<(), ModelError> {
        let usage = RecordedUsage {
            model: Some(model.to_owned()),
            tokens,
            api_duration_ms: Some(duration.as_millis().try_into().unwrap_or(u64::MAX)),
            activity: None,
            effort: None,
        };
        self.background.record_usage(&usage);
        if let Some(recorder) = crate::agent_profiles::SESSION_USAGE
            .try_with(Clone::clone)
            .ok()
            .flatten()
        {
            recorder.record(usage).map_err(|error| {
                ModelError::Protocol(format!("cannot save {} usage: {error}", self.kind.name()))
            })?;
        }
        Ok(())
    }
}

enum Input {
    Search {
        query: String,
        allowed: Vec<String>,
        blocked: Vec<String>,
    },
    Fetch {
        url: Url,
        prompt: String,
        offset: Option<usize>,
    },
}

impl Input {
    fn parse(kind: WebTool, value: &Value) -> Result<Self, ToolOutput> {
        let text = |key: &str| {
            value[key]
                .as_str()
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned)
                .ok_or_else(|| ToolOutput::rejected(format!("{} requires {key}.", kind.name())))
        };
        match kind {
            WebTool::Search => {
                let query = text("query")?;
                let allowed = domains(value.get("allowed_domains"))?;
                let blocked = domains(value.get("blocked_domains"))?;
                if !allowed.is_empty() && !blocked.is_empty() {
                    return Err(ToolOutput::rejected(
                        "WebSearch accepts either allowed_domains or blocked_domains.",
                    ));
                }
                Ok(Self::Search {
                    query,
                    allowed,
                    blocked,
                })
            }
            WebTool::Fetch => {
                let url = public_url(&text("url")?)?;
                let prompt = text("prompt")?;
                let offset = value.get("offset").map(|offset| {
                    offset.as_u64().filter(|offset| *offset <= MAX_WEB_FETCH_OFFSET)
                        .and_then(|offset| usize::try_from(offset).ok())
                        .ok_or_else(|| ToolOutput::rejected("WebFetch offset must be a nonnegative integer within the documented range."))
                }).transpose()?;
                Ok(Self::Fetch {
                    url,
                    prompt,
                    offset,
                })
            }
        }
    }

    fn target(&self) -> &str {
        match self {
            Self::Search { query, .. } => query,
            Self::Fetch { url, .. } => url.as_str(),
        }
    }

    fn host(&self) -> Option<&str> {
        match self {
            Self::Search { .. } => None,
            Self::Fetch { url, .. } => url.domain(),
        }
    }
}

fn domains(value: Option<&Value>) -> Result<Vec<String>, ToolOutput> {
    let invalid = || {
        ToolOutput::rejected(
            "WebSearch domain filters require a list of domains without a URL scheme.",
        )
    };
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|text| {
                    !text.is_empty() && !text.contains("://") && !text.contains(char::is_whitespace)
                })
                .map(str::to_owned)
                .ok_or_else(invalid)
        })
        .collect()
}

fn public_url(value: &str) -> Result<Url, ToolOutput> {
    let error =
        || ToolOutput::rejected("WebFetch requires an HTTP(S) URL with a public domain name.");
    let mut url = Url::parse(value).map_err(|_| error())?;
    let host = url
        .domain()
        .map(|host| host.trim_end_matches('.'))
        .filter(|host| host.contains('.') && !host.ends_with(".localhost"))
        .ok_or_else(error)?;
    if !matches!(url.scheme(), "https" | "http")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(error());
    }
    let host = host.to_owned();
    url.set_host(Some(&host)).map_err(|_| error())?;
    url.set_fragment(None);
    Ok(url)
}

#[async_trait]
impl Tool for Web {
    fn available(&self) -> bool {
        self.rules.permits_tool(self.kind.name())
            && (self.kind != WebTool::Search || self.client.search_available())
    }

    fn spec(&self) -> ToolSpec {
        spec(self.kind)
    }

    fn interruptible(&self) -> bool {
        true
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    async fn run(&self, value: Value, _: &ToolContext) -> ToolOutput {
        let mut input = match Input::parse(self.kind, &value) {
            Ok(input) => input,
            Err(error) => return error,
        };
        match self
            .rules
            .approve_web_tool(
                self.kind,
                input.target(),
                input.host(),
                self.approve,
                &value,
            )
            .await
        {
            Ok(None) => {}
            Ok(Some(replacement)) => {
                input = match Input::parse(self.kind, &replacement.input) {
                    Ok(input) => input,
                    Err(error) => return error,
                };
                if !self.rules.permits_web_replacement(
                    self.kind,
                    input.host(),
                    replacement.from_hook,
                ) {
                    return ToolOutput::rejected(
                        "Web request replacement denied by Claude Code settings.",
                    );
                }
            }
            Err(error) => return error,
        }
        let client = match self.client.connected().await {
            Ok(client) => client,
            Err(error) => {
                return ToolOutput::error(format!("{} failed: {error}", self.kind.name()));
            }
        };
        let result = match input {
            Input::Search {
                query,
                allowed,
                blocked,
            } => {
                let active = active_search_limit();
                if !active
                    .as_ref()
                    .unwrap_or(&self.search_limit)
                    .take(Instant::now())
                {
                    return ToolOutput::ok(format!(
                        "The WebSearch limit was reached. Continue with the information already gathered and mention the limit in your answer. If more searches are necessary, ask the user to raise {SEARCH_CAP_ENV}."
                    ));
                }
                client
                    .web_search_with_usage(&query, &allowed, &blocked, |model, tokens, duration| {
                        self.record_web_usage(model, tokens, duration)
                    })
                    .await
                    .map(|results| json!({"query":query, "results":results}))
            }
            Input::Fetch {
                url,
                prompt,
                offset,
            } => {
                let redirect = |next: &Url| self.rules.permits_web_fetch_redirect(next.domain());
                let page =
                    offset.or_else(|| matches!(self.client, WebClient::Standalone(_)).then_some(0));
                client
                    .web_fetch_with_usage(
                        &url,
                        &prompt,
                        page,
                        redirect,
                        |model, tokens, duration| self.record_web_usage(model, tokens, duration),
                    )
                    .await
            }
        };
        match result {
            Ok(result) => ToolOutput::ok(result.to_string())
                .bounded(noa_code_core::TOOL_RESULT_MAX_CHARS)
                .with_response(result),
            Err(error) => ToolOutput::error(format!("{} failed: {error}", self.kind.name())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_searches_share_a_capped_balance_that_refills_without_losing_fractions() {
        let mut limit = SearchLimit::new(true, Some(1), None);
        let child = limit.clone();
        let now = Instant::now() + Duration::from_secs(600);
        assert!(child.take(now));
        limit.start_turn();
        assert!(!limit.take(now));
        assert!(!limit.take(now + Duration::from_secs(35)));
        assert!(child.take(now + Duration::from_secs(36)));
        assert!(!limit.take(now + Duration::from_secs(36)));
        limit.clear();
        assert!(limit.take(now));
        assert!(!child.take(now + Duration::from_secs(36)));
    }

    #[tokio::test]
    async fn sdk_turn_starts_a_new_limit_and_keeps_the_older_subagents_budget() {
        let mut limit = SearchLimit::new(false, Some(1), None);
        let child = with_search_limit(Some(limit.clone()), async {
            let first = active_search_limit().unwrap();
            assert!(first.take(Instant::now()));
            active_search_limit()
        })
        .await;
        limit.start_turn();
        with_search_limit(Some(limit), async {
            let next = active_search_limit().unwrap();
            assert!(next.take(Instant::now()));
            let prior_turn_available = tokio::spawn(with_search_limit(child, async {
                active_search_limit()
                    .unwrap()
                    .take(Instant::now() + Duration::from_secs(3600))
            }))
            .await
            .unwrap();
            assert!(!prior_turn_available);
            assert!(!next.take(Instant::now()));
        })
        .await;
    }

    #[tokio::test]
    async fn web_search_counts_only_approved_valid_calls_and_returns_a_notice_at_the_cap() {
        let rules = Arc::new(PermissionRules::default());
        let limit = SearchLimit::new(false, Some(1), None);
        let mut web = Web {
            kind: WebTool::Search,
            client: WebClient::Session(Arc::new(AnthropicClient::new(
                "fixture".into(),
                "invalid URL".into(),
            ))),
            rules,
            approve: |_| false,
            search_limit: limit,
            background: Default::default(),
        };
        let context = ToolContext { cwd: ".".into() };
        let input = json!({"query":"Example"});
        assert!(web.run(input.clone(), &context).await.is_error);
        web.approve = |_| true;
        assert!(web.run(json!({"query":""}), &context).await.is_error);
        let dispatched = web.run(input.clone(), &context).await;
        assert!(
            dispatched.content.contains("cannot build request"),
            "{}",
            dispatched.content
        );
        let limited = web.run(input, &context).await;
        assert!(!limited.is_error);
        assert!(limited.content.contains("The WebSearch limit was reached"));
        assert_eq!(web.background.spend().result().1, json!({}));
    }

    #[tokio::test]
    async fn reported_web_search_usage_is_restored_into_sdk_model_totals() {
        let journal = noa_code_agent::SessionJournal::default();
        let web = Web {
            kind: WebTool::Search,
            client: WebClient::Session(Arc::new(AnthropicClient::new(
                "fixture".into(),
                "https://example.test".into(),
            ))),
            rules: Arc::default(),
            approve: |_| true,
            search_limit: SearchLimit::new(false, None, None),
            background: Default::default(),
        };
        crate::agent_profiles::SESSION_USAGE
            .scope(Some(journal.usage_recorder()), async {
                for (model, requests) in [
                    ("claude-opus-5-5", 2),
                    ("claude-sonnet-5-5", 1),
                    ("claude-opus-5-5", 3),
                ] {
                    web.record_web_usage(
                        model,
                        TokenUsage {
                            input_tokens: Some(10),
                            output_tokens: Some(4),
                            web_search_requests: Some(requests),
                            ..TokenUsage::default()
                        },
                        Duration::from_millis(1),
                    )
                    .unwrap();
                }
            })
            .await;
        let model_usage = web.background.spend().result().1;
        assert_eq!(model_usage["claude-opus-5-5"]["webSearchRequests"], 5);
        assert_eq!(model_usage["claude-sonnet-5-5"]["webSearchRequests"], 1);
        let resumed = crate::usage_view::Spend::default();
        resumed.restore(&journal.recorded_usage());
        assert_eq!(resumed.result().1, model_usage);
    }

    #[test]
    fn launch_settings_set_the_search_cap_and_refill_rate() {
        let dir = noa_code_tools::tempdir().unwrap();
        let launch = json!({"env":{
            "CLAUDE_CODE_MAX_WEB_SEARCHES_PER_SESSION":"1",
            "CLAUDE_CODE_WEB_SEARCH_REFILLS_PER_HOUR":"60"
        }});
        let settings = Settings::load_with_managed(
            dir.path(),
            None,
            noa_code_agent::InstructionSources::ALL,
            Some(("--settings".into(), launch.as_object().unwrap().clone())),
            &dir.path().join("managed"),
        )
        .unwrap();
        let limit = settings.web_search_limit(false);
        let now = Instant::now();
        assert!(limit.take(now));
        assert!(!limit.take(now + Duration::from_secs(59)));
        assert!(limit.take(now + Duration::from_secs(60)));
    }

    #[test]
    fn fetch_normalizes_the_approved_host_and_rejects_non_public_url_forms() {
        let url = public_url("https://DOCS.Example./docs#fragment").unwrap();
        assert_eq!(url.as_str(), "https://docs.example/docs");
        for value in [
            "http://localhost/",
            "http://127.0.0.1/",
            "http://[::1]/",
            "https://user:password@docs.example/",
            "file:///tmp/file",
        ] {
            assert!(public_url(value).is_err(), "{value}");
        }
    }

    #[test]
    fn search_passes_one_domain_filter_and_rejects_combined_filters() {
        let input = json!({"query":"Rust", "allowed_domains":["rust-lang.org"]});
        let Input::Search {
            query,
            allowed,
            blocked,
        } = Input::parse(WebTool::Search, &input).unwrap()
        else {
            panic!("expected search input");
        };
        assert_eq!(query, "Rust");
        assert_eq!(allowed, ["rust-lang.org"]);
        assert!(blocked.is_empty());
        let input = json!({
            "query":"Rust", "allowed_domains":["rust-lang.org"], "blocked_domains":["docs.rs"]
        });
        assert!(Input::parse(WebTool::Search, &input).is_err());
    }
}
