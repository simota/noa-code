use std::collections::BTreeMap;

use noa_code_anthropic::{CacheTtl, strip_extended_context_suffix};
use serde_json::Value;

use super::model_catalog::{family_alias, model_id_family};
use super::session_model::family_model_environment;
use super::{
    DISABLE_PROMPT_CACHING, ENABLE_HOUR_CACHE, ENABLE_HOUR_CACHE_BEDROCK, FORCE_FIVE_MINUTE_CACHE,
    PROMPT_CACHE_TTL, PROMPT_CACHE_TTL_ENV, SUBAGENT_CACHE_TTL, SUBAGENT_CACHE_TTL_ENV, Settings,
};

const MODEL_CACHE_SWITCHES: [(&str, &str); 4] = [
    ("haiku", "DISABLE_PROMPT_CACHING_HAIKU"),
    ("sonnet", "DISABLE_PROMPT_CACHING_SONNET"),
    ("opus", "DISABLE_PROMPT_CACHING_OPUS"),
    ("fable", "DISABLE_PROMPT_CACHING_FABLE"),
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModelCaching {
    disabled_all: bool,
    disabled: Vec<(&'static str, Option<String>)>,
    overrides: BTreeMap<String, String>,
}

impl ModelCaching {
    pub(crate) fn encode(&self) -> Value {
        let models = Value::Array(
            self.disabled
                .iter()
                .map(|(family, pinned)| serde_json::json!([family, pinned]))
                .collect(),
        );
        if self.disabled_all {
            serde_json::json!({"all": true, "models": models})
        } else {
            models
        }
    }

    pub(crate) fn decode(frame: &Value, overrides: BTreeMap<String, String>) -> Self {
        let disabled = frame
            .as_array()
            .or_else(|| frame["models"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let family = MODEL_CACHE_SWITCHES
                    .iter()
                    .map(|(family, _)| *family)
                    .find(|family| entry[0].as_str() == Some(family))?;
                Some((family, entry[1].as_str().map(str::to_owned)))
            })
            .collect();
        Self {
            disabled_all: frame["all"] == true,
            disabled,
            overrides,
        }
    }

    pub(crate) fn disabled_for(&self, model: &str) -> bool {
        if self.disabled_all {
            return true;
        }
        let model = strip_extended_context_suffix(model).unwrap_or(model);
        let source = self
            .overrides
            .iter()
            .find_map(|(id, target)| (target == model).then_some(id.as_str()))
            .unwrap_or(model);
        self.disabled.iter().any(|(family, pinned)| {
            pinned.as_deref() == Some(model)
                || family_alias(source) == Some(*family)
                || model_id_family(source) == Some(*family)
        })
    }
}

impl Settings {
    pub fn prompt_cache_ttl(&self) -> CacheTtl {
        self.cache_ttl(PROMPT_CACHE_TTL, PROMPT_CACHE_TTL_ENV)
    }

    pub(crate) fn model_caching(&self) -> ModelCaching {
        ModelCaching {
            disabled_all: self
                .compaction_environment(DISABLE_PROMPT_CACHING)
                .as_deref()
                == Some("1"),
            disabled: MODEL_CACHE_SWITCHES
                .iter()
                .filter(|(_, switch)| self.compaction_environment(switch).as_deref() == Some("1"))
                .map(|(family, _)| {
                    let pinned = family_model_environment(family)
                        .and_then(|key| self.model_environment(key))
                        .filter(|model| !model.trim().is_empty());
                    (*family, pinned)
                })
                .collect(),
            overrides: self.model_overrides.clone(),
        }
    }

    pub fn subagent_prompt_cache_ttl(&self) -> CacheTtl {
        self.cache_ttl(SUBAGENT_CACHE_TTL, SUBAGENT_CACHE_TTL_ENV)
    }

    fn cache_ttl(&self, setting: &str, environment: &str) -> CacheTtl {
        if self
            .compaction_environment(DISABLE_PROMPT_CACHING)
            .as_deref()
            == Some("1")
        {
            return CacheTtl::Disabled;
        }
        if self
            .compaction_environment(FORCE_FIVE_MINUTE_CACHE)
            .as_deref()
            == Some("1")
        {
            return CacheTtl::FiveMinutes;
        }
        let parse = |value: &str| match value {
            "1h" => Some(CacheTtl::OneHour),
            "5m" => Some(CacheTtl::FiveMinutes),
            _ => None,
        };
        self.compaction_environment(environment)
            .as_deref()
            .and_then(parse)
            .or_else(|| {
                self.layers
                    .iter()
                    .rev()
                    .find_map(|layer| parse(layer.get(setting)?.as_str()?))
            })
            .unwrap_or_else(|| {
                if [ENABLE_HOUR_CACHE, ENABLE_HOUR_CACHE_BEDROCK]
                    .iter()
                    .any(|name| self.compaction_environment(name).as_deref() == Some("1"))
                {
                    CacheTtl::OneHour
                } else {
                    CacheTtl::FiveMinutes
                }
            })
    }
}
