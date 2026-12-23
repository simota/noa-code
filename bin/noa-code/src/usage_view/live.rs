use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_agent::{PromptCacheHistory, RecordedUsage, SessionJournal};
use noa_code_anthropic::CacheTtl;

use super::account::{AccountUsage, prepend_account_usage};
use super::pricing::Pricing;

pub(crate) struct WorkingUsage {
    pub(crate) provider: String,
    pub(crate) transcript: Option<PathBuf>,
    pub(crate) usage: Vec<RecordedUsage>,
    pub(crate) cache: PromptCacheHistory,
    pub(crate) cache_ttl: CacheTtl,
    pub(crate) pricing: Pricing,
}

impl WorkingUsage {
    pub(crate) fn report(&self, command: &str) -> String {
        if command == "cost" {
            self.pricing.report(&self.provider, &self.usage)
        } else {
            self.pricing
                .session_report(&self.provider, &self.usage, &self.cache, self.cache_ttl)
        }
    }

    pub(crate) async fn activity(self) -> String {
        tokio::task::spawn_blocking(move || self.activity_report())
            .await
            .unwrap_or_else(|error| format!("Cannot read local activity: {error}"))
    }

    fn activity_report(&self) -> String {
        match crate::activity::Activity::load_with_usage(self.transcript.as_deref(), &self.usage) {
            Ok(activity) => activity.report(crate::activity::Period::All),
            Err(error) => format!("Cannot read local activity: {error}"),
        }
    }
}

#[derive(Clone)]
pub(crate) struct LiveReport {
    background_id: String,
    transcript: Option<PathBuf>,
    initial_usage: Option<Arc<WorkingUsage>>,
    pricing: Pricing,
    cache_ttl: CacheTtl,
    usage_api: Option<Arc<crate::providers::Api>>,
}

impl LiveReport {
    pub(crate) fn new(
        background_id: &str,
        (provider, api): (&str, Option<&crate::providers::Api>),
        journal: Option<&SessionJournal>,
        pricing: &Pricing,
        cache_ttl: CacheTtl,
    ) -> Self {
        let transcript = journal.and_then(SessionJournal::path).map(Path::to_owned);
        let initial_usage = transcript.is_none().then(|| {
            Arc::new(WorkingUsage {
                provider: provider.into(),
                transcript: None,
                usage: journal
                    .map_or_else(Vec::new, |journal| journal.recorded_usage().into_owned()),
                cache: journal.map_or_else(PromptCacheHistory::default, |journal| {
                    journal.context().prompt_cache.clone()
                }),
                cache_ttl,
                pricing: pricing.clone(),
            })
        });
        Self {
            background_id: background_id.to_owned(),
            transcript,
            initial_usage,
            pricing: pricing.clone(),
            cache_ttl,
            usage_api: api
                .filter(|_| provider == "anthropic")
                .cloned()
                .map(Arc::new),
        }
    }

    pub(crate) fn cached_account(&self) -> String {
        AccountUsage::cached(
            self.usage_api
                .as_ref()
                .and_then(|api| api.rate_limits.as_ref()),
        )
        .report(false)
    }

    pub(crate) fn refresh_account(
        &self,
        previous: String,
    ) -> Option<tokio::task::JoinHandle<String>> {
        let api = self.usage_api.clone()?;
        Some(tokio::spawn(async move {
            AccountUsage::refreshed_report(&api, &previous, false).await
        }))
    }

    pub(crate) fn render(self, command: &str, account: &str) -> String {
        let transcript = self.transcript.map_or_else(
            || crate::background_sessions::session_transcript(&self.background_id),
            |path| Ok(Some(path)),
        );
        let saved = match transcript.and_then(|path| {
            path.map(|path| noa_code_agent::Session::read(&path).map(|saved| (path, saved)))
                .transpose()
        }) {
            Ok(Some((path, saved))) => Some(WorkingUsage {
                provider: saved.config.provider,
                transcript: Some(path),
                usage: saved.context.recorded_usage,
                cache: saved.context.prompt_cache,
                cache_ttl: self.cache_ttl,
                pricing: self.pricing,
            }),
            Ok(None) => None,
            Err(error) => return format!("Cannot read session usage: {error}"),
        };
        let usage = saved
            .as_ref()
            .or(self.initial_usage.as_deref())
            .expect("session usage");
        match command {
            "stats" => usage.activity_report(),
            "cost" => usage.report(command),
            _ => {
                let session = prepend_account_usage(usage.report(command), account);
                format!("{session}\n\n{}", usage.activity_report())
            }
        }
    }
}
