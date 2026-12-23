use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use noa_code_agent::{AccessFallback, is_model_access_refusal};
use noa_code_anthropic::{CacheTtl, ThinkingConfig, ThinkingMode};
use noa_code_core::{Block, Message, ModelClient, ModelError, Request, Role};
use serde_json::{Value, json};

use crate::providers::Api;
use crate::settings::{Settings, enabled_switch};

pub(crate) const DISABLE_FALLBACK: &str = "CLAUDE_CODE_DISABLE_MODEL_ACCESS_FALLBACK";
pub(crate) const SKIP_MEMORY: &str = "CLAUDE_CODE_SKIP_MODEL_ACCESS_MEMORY";
const MEMORY_SECONDS: u64 = 24 * 60 * 60;
const RECHECK_SECONDS: u64 = 10 * 60;
const RELEASES: [&[&str]; 2] = [
    &[
        "claude-opus-5-5",
        "claude-opus-5",
        "claude-opus-4-8",
        "claude-opus-4-7",
    ],
    &["claude-sonnet-5-5", "claude-sonnet-5", "claude-sonnet-4-6"],
];

#[derive(Clone)]
pub(crate) struct Plan {
    models: Vec<String>,
    pub(crate) refused: AccessFallback,
}

impl Plan {
    pub(crate) fn for_launch(settings: &Settings, requested: Option<&str>) -> Option<Self> {
        let (default, sonnet) = settings.unpinned_default_models(requested)?;
        Some(Self {
            models: candidates(&default, &sonnet),
            refused: AccessFallback::default(),
        })
    }

    pub(crate) fn is_default(&self, model: &str) -> bool {
        self.models[0] == model
    }

    pub(crate) fn fallbacks_after(&self, model: &str) -> Option<&[String]> {
        let position = self.models.iter().position(|known| known == model)?;
        if !self.models[..position]
            .iter()
            .all(|earlier| self.refused.refused(earlier))
        {
            return None;
        }
        let rest = &self.models[position + 1..];
        (!rest.is_empty()).then_some(rest)
    }

    pub(crate) async fn check_at_startup(&self, settings: &Settings, api: &Api) -> Option<String> {
        let scope = api.model_access_scope()?;
        let path = (!settings
            .model_environment(SKIP_MEMORY)
            .is_some_and(|value| enabled_switch(&value)))
        .then(memory_path)
        .flatten();
        let mut memory = Memory::load(path, now());
        let chosen = choose(&self.models, &scope, &mut memory, async |model: &str| {
            probe(api, model).await
        })
        .await;
        memory.save();
        for model in &self.models[..chosen.unwrap_or(0)] {
            self.refused.refuse(model);
        }
        chosen.map(|index| self.models[index].clone())
    }
}

pub(crate) fn notice(fallback: &str, model: &str) -> String {
    format!("Switched to {fallback} because {model} is not available")
}

pub(crate) fn fallback_disabled(settings: &Settings) -> bool {
    settings
        .model_environment(DISABLE_FALLBACK)
        .is_some_and(|value| enabled_switch(&value))
}

fn candidates(default: &str, sonnet: &str) -> Vec<String> {
    let mut models = releases(default);
    if default
        .find("claude-")
        .is_some_and(|start| default[start..].starts_with("claude-opus-"))
        && !models.iter().any(|model| model == sonnet)
    {
        models.push(sonnet.to_owned());
    }
    models
}

pub(crate) fn releases(default: &str) -> Vec<String> {
    let mut models = vec![default.to_owned()];
    let Some(start) = default.find("claude-") else {
        return models;
    };
    let (prefix, release) = default.split_at(start);
    for family in RELEASES {
        if let Some(position) = family.iter().position(|known| *known == release) {
            models.extend(
                family[position + 1..]
                    .iter()
                    .map(|older| format!("{prefix}{older}")),
            );
        }
    }
    models
}

async fn choose(
    models: &[String],
    scope: &str,
    memory: &mut Memory,
    mut probe: impl AsyncFnMut(&str) -> bool,
) -> Option<usize> {
    for (index, model) in models.iter().enumerate() {
        if memory.refuses(scope, model, index == 0) {
            continue;
        }
        if probe(model).await {
            memory.forget(scope, model);
            return (index > 0).then_some(index);
        }
        memory.refuse(scope, model);
    }
    None
}

async fn probe(api: &Api, model: &str) -> bool {
    !matches!(invoke(api, model).await, Err(error) if is_model_access_refusal(&error))
}

pub(crate) async fn invoke(api: &Api, model: &str) -> Result<(), ModelError> {
    let mut client = api.clone().anthropic_client_for(model.to_owned());
    client.max_tokens = 1;
    client.effort = "low".into();
    let client = client
        .with_cache_ttl(CacheTtl::Disabled)
        .with_thinking(ThinkingConfig {
            mode: ThinkingMode::Disabled,
            ..ThinkingConfig::default()
        });
    let messages = [Message {
        role: Role::User,
        blocks: vec![Block::Text("hi".into())],
    }];
    let request = Request {
        system: "",
        tools: &[],
        messages: &messages,
    };
    client.send(&request, &mut |_| {}).await.map(|_| ())
}

fn memory_path() -> Option<PathBuf> {
    crate::managed_sessions::state_directory()
        .ok()
        .map(|state| state.join("model-access.json"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

struct Refusal {
    scope: String,
    model: String,
    refused_at: u64,
    checked_at: u64,
}

struct Memory {
    path: Option<PathBuf>,
    now: u64,
    refusals: Vec<Refusal>,
    changed: bool,
}

impl Memory {
    fn load(path: Option<PathBuf>, now: u64) -> Self {
        let refusals = path
            .as_deref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|data| data["refusals"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|entry| {
                Some(Refusal {
                    scope: entry["scope"].as_str()?.to_owned(),
                    model: entry["model"].as_str()?.to_owned(),
                    refused_at: entry["refused_at"].as_u64()?,
                    checked_at: entry["checked_at"].as_u64()?,
                })
            })
            .filter(|refusal| now.saturating_sub(refusal.refused_at) < MEMORY_SECONDS)
            .collect();
        Self {
            path,
            now,
            refusals,
            changed: false,
        }
    }

    fn position(&self, scope: &str, model: &str) -> Option<usize> {
        self.refusals
            .iter()
            .position(|refusal| refusal.scope == scope && refusal.model == model)
    }

    fn refuses(&self, scope: &str, model: &str, current_default: bool) -> bool {
        self.position(scope, model).is_some_and(|index| {
            !current_default
                || self.now.saturating_sub(self.refusals[index].checked_at) < RECHECK_SECONDS
        })
    }

    fn refuse(&mut self, scope: &str, model: &str) {
        self.changed = true;
        match self.position(scope, model) {
            Some(index) => self.refusals[index].checked_at = self.now,
            None => self.refusals.push(Refusal {
                scope: scope.into(),
                model: model.into(),
                refused_at: self.now,
                checked_at: self.now,
            }),
        }
    }

    fn forget(&mut self, scope: &str, model: &str) {
        if let Some(index) = self.position(scope, model) {
            self.refusals.remove(index);
            self.changed = true;
        }
    }

    fn save(&self) {
        let Some(path) = self.path.as_deref().filter(|_| self.changed) else {
            return;
        };
        let refusals: Vec<_> = self
            .refusals
            .iter()
            .map(|refusal| {
                json!({
                    "scope": refusal.scope,
                    "model": refusal.model,
                    "refused_at": refusal.refused_at,
                    "checked_at": refusal.checked_at,
                })
            })
            .collect();
        let _ = write(path, &json!({ "refusals": refusals }).to_string());
    }
}

fn write(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::settings::replace_file_contents(path, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_try_earlier_versions_then_the_default_sonnet_for_opus() {
        assert_eq!(
            candidates(
                "us.anthropic.claude-opus-5-5",
                "us.anthropic.claude-sonnet-4-5-20250929-v1:0"
            ),
            [
                "us.anthropic.claude-opus-5-5",
                "us.anthropic.claude-opus-5",
                "us.anthropic.claude-opus-4-8",
                "us.anthropic.claude-opus-4-7",
                "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
            ]
        );
        assert_eq!(
            candidates("claude-sonnet-5-5", "claude-sonnet-5-5"),
            ["claude-sonnet-5-5", "claude-sonnet-5", "claude-sonnet-4-6"]
        );
        assert_eq!(
            candidates("claude-opus-4-7", "claude-sonnet-5-5"),
            ["claude-opus-4-7", "claude-sonnet-5-5"]
        );
    }

    fn models() -> Vec<String> {
        ["claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5"]
            .map(str::to_owned)
            .to_vec()
    }

    async fn run(memory: &mut Memory, available: &[&str]) -> (Option<usize>, Vec<String>) {
        let mut probed = Vec::new();
        let chosen = choose(&models(), "scope", memory, async |model: &str| {
            probed.push(model.to_owned());
            available.contains(&model)
        })
        .await;
        (chosen, probed)
    }

    #[tokio::test]
    async fn startup_check_stays_on_an_available_default() {
        let mut memory = Memory::load(None, 1_000);
        assert_eq!(
            run(&mut memory, &["claude-opus-5-5"]).await,
            (None, vec!["claude-opus-5-5".to_owned()])
        );
    }

    #[tokio::test]
    async fn startup_check_falls_back_and_remembers_refusals_for_a_day() {
        let directory = std::env::temp_dir().join(format!(
            "noa-code-model-access-{}-{}",
            std::process::id(),
            now()
        ));
        let path = directory.join("state/noa-code/model-access.json");
        let start = 1_000_000;
        let mut memory = Memory::load(Some(path.clone()), start);
        assert_eq!(
            run(&mut memory, &["claude-sonnet-5-5"]).await,
            (
                Some(2),
                ["claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5"]
                    .map(str::to_owned)
                    .to_vec()
            )
        );
        memory.save();

        let mut soon = Memory::load(Some(path.clone()), start + 60);
        assert_eq!(
            run(&mut soon, &["claude-sonnet-5-5"]).await,
            (Some(2), vec!["claude-sonnet-5-5".to_owned()])
        );

        let mut later = Memory::load(Some(path.clone()), start + RECHECK_SECONDS + 1);
        assert_eq!(
            run(&mut later, &["claude-opus-5-5"]).await,
            (None, vec!["claude-opus-5-5".to_owned()])
        );
        later.save();
        let after_recheck = Memory::load(Some(path.clone()), start + RECHECK_SECONDS + 2);
        assert!(!after_recheck.refuses("scope", "claude-opus-5-5", true));
        assert!(after_recheck.refuses("scope", "claude-opus-5", false));
        after_recheck.save();

        let mut next_day = Memory::load(Some(path), start + MEMORY_SECONDS);
        assert!(!next_day.refuses("scope", "claude-opus-5", false));
        assert_eq!(
            run(&mut next_day, &["claude-opus-5"]).await.1,
            ["claude-opus-5-5", "claude-opus-5"].map(str::to_owned)
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn refusals_are_not_written_without_a_memory_file() {
        let mut memory = Memory::load(None, 5);
        run(&mut memory, &[]).await;
        memory.save();
        let mut again = Memory::load(None, 6);
        assert_eq!(run(&mut again, &[]).await.1.len(), 3);
    }

    #[test]
    fn plan_lists_fallbacks_after_the_current_model() {
        let plan = Plan {
            models: models(),
            refused: AccessFallback::default(),
        };
        assert_eq!(
            plan.fallbacks_after("claude-opus-5-5").map(<[_]>::len),
            Some(2)
        );
        assert_eq!(plan.fallbacks_after("claude-opus-5"), None);
        plan.refused.refuse("claude-opus-5-5");
        assert_eq!(
            plan.fallbacks_after("claude-opus-5"),
            Some(&["claude-sonnet-5-5".to_owned()][..])
        );
        assert_eq!(plan.fallbacks_after("claude-sonnet-5-5"), None);
        assert_eq!(plan.fallbacks_after("claude-opus-4-8"), None);
    }
}
