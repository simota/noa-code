use super::*;

const IDLE_COMPACT_AFTER: Duration = Duration::from_secs(59 * 60);
const HOUR_CACHE_TTL: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct IdleModel {
    pub(crate) name: String,
    pub(super) effort: String,
    pub(super) thinking: ThinkingConfig,
}

impl IdleModel {
    pub(crate) fn new(
        agent: &Agent,
        config: &noa_code_agent::SessionConfig,
        thinking: ThinkingConfig,
    ) -> Self {
        Self {
            name: agent
                .client
                .selected_for_request()
                .map_or_else(|| config.model.clone(), |(name, _)| name.to_owned()),
            effort: config.effort.clone(),
            thinking,
        }
    }
}

pub(crate) struct IdleRequest {
    pub(super) model: IdleModel,
    pub(super) system: String,
    pub(super) tools: Vec<ToolSpec>,
    pub(super) catalog: Option<(String, Vec<ToolSpec>)>,
    pub(super) messages: Vec<Message>,
    pub(super) started_at: Instant,
    pub(super) started_wall: SystemTime,
    pub(super) tokens: Option<u64>,
    pub(super) finished: bool,
}

impl IdleRequest {
    pub(super) fn cached_tokens(usage: &TokenUsage) -> Option<u64> {
        let cached = usage.cache_read_input_tokens.unwrap_or_default() > 0
            || usage.cache_write_input_tokens.unwrap_or_default() > 0;
        usage
            .input_tokens
            .filter(|_| cached)
            .map(|input| input.saturating_add(usage.output_tokens.unwrap_or_default()))
    }

    pub(super) fn deadline(
        &self,
        minimum: u64,
        now: Instant,
        wall_time: SystemTime,
    ) -> Option<Instant> {
        (self.cache_is_warm(now, wall_time) && self.tokens.is_some_and(|count| count >= minimum))
            .then_some(self.started_at + IDLE_COMPACT_AFTER)
    }

    pub(super) fn cache_is_warm(&self, now: Instant, wall_time: SystemTime) -> bool {
        now.saturating_duration_since(self.started_at) < HOUR_CACHE_TTL
            && wall_time
                .duration_since(self.started_wall)
                .is_ok_and(|elapsed| elapsed < HOUR_CACHE_TTL)
    }
}

impl Terminal {
    pub(crate) fn prepare_idle_compaction(&mut self, model: Option<IdleModel>) {
        self.idle_model = model;
        self.idle_request = None;
    }

    pub(crate) fn idle_compaction_deadline(
        &self,
        model: &IdleModel,
        history: &History,
        min_tokens: u64,
    ) -> Option<Instant> {
        let request = self.idle_request.as_ref()?;
        (history.1 == Some(StopReason::EndTurn)
            && !self.background.has_running_tasks()
            && request.model == *model
            && request.finished
            && request.messages.last() == history.0.last())
        .then(|| request.deadline(min_tokens, Instant::now(), SystemTime::now()))
        .flatten()
    }

    pub(crate) fn take_idle_request(&mut self) -> Option<IdleRequest> {
        self.idle_request.take()
    }
}
