use noa_code_anthropic::strip_extended_context_suffix;

use crate::providers::requires_explicit_model;

use super::session_model::family_model_environment;

pub(super) fn family_alias(name: &str) -> Option<&str> {
    let name = strip_extended_context_suffix(name).unwrap_or(name);
    if name == "best" {
        return Some("opus");
    }
    family_model_environment(name).map(|_| name)
}

pub fn is_opus_plan(model: &str) -> bool {
    strip_extended_context_suffix(model).unwrap_or(model) == "opusplan"
}

pub(crate) const SMALL_MODEL_PINS: [&str; 2] = [
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
];

pub(crate) fn pinned_small_model(value: impl FnMut(&str) -> Option<String>) -> Option<String> {
    SMALL_MODEL_PINS
        .into_iter()
        .filter_map(value)
        .find(|model| !model.trim().is_empty() && !requires_explicit_model(model))
        .map(model_id)
}

pub fn model_id(model: String) -> String {
    match model.as_str() {
        "default" | "opus" | "best" | "opus[1m]" => "claude-opus-5-5".into(),
        "sonnet" | "sonnet[1m]" => "claude-sonnet-5-5".into(),
        "haiku" => "claude-haiku-5-5".into(),
        "fable" | "fable[1m]" => "claude-fable-5-2".into(),
        _ => model,
    }
}

pub(super) fn model_effort_default(model: &str, fallback: &str) -> String {
    match canonical_id(model) {
        "claude-fable-5-2" | "claude-opus-5-5" | "claude-sonnet-5-5" | "claude-haiku-5-5" => {
            "medium"
        }
        "claude-opus-4-7" => "xhigh",
        _ => fallback,
    }
    .into()
}

pub(super) fn known_model_behavior(model: &str) -> bool {
    let model = canonical_id(model);
    [
        "claude-opus-4-",
        "claude-sonnet-4-",
        "claude-haiku-4-",
        "claude-opus-5",
        "claude-sonnet-5",
        "claude-haiku-5",
        "claude-fable-",
        "claude-mythos-",
    ]
    .iter()
    .any(|prefix| model.starts_with(prefix))
}

pub(super) const KNOWN_ANTHROPIC_MODELS: &[&str] = &[
    "claude-fable-5",
    "claude-fable-5-1",
    "claude-fable-5-2",
    "claude-mythos-preview",
    "claude-mythos-5",
    "claude-mythos-5-1",
    "claude-mythos-5-2",
    "claude-opus-5",
    "claude-opus-5-5",
    "claude-opus-4-8",
    "claude-opus-4-7",
    "claude-opus-4-6",
    "claude-opus-4-5",
    "claude-opus-4-5-20251101",
    "claude-opus-4-1-20250805",
    "claude-opus-4-20250514",
    "claude-sonnet-5",
    "claude-sonnet-5-5",
    "claude-sonnet-4-6",
    "claude-sonnet-4-5",
    "claude-sonnet-4-5-20250929",
    "claude-sonnet-4-20250514",
    "claude-haiku-5-5",
    "claude-haiku-4-5",
    "claude-haiku-4-5-20251001",
    "claude-3-7-sonnet-20250219",
    "claude-3-5-haiku-20241022",
    "claude-3-haiku-20240307",
];

const MODEL_SUGGESTION_ALIASES: &[&str] = &["sonnet", "opus", "haiku", "fable", "best", "opusplan"];
const MODEL_SUGGESTION_IDS: &[&str] = &[
    "claude-opus-4-5",
    "claude-opus-4-6",
    "claude-opus-4-7",
    "claude-opus-4-8",
    "claude-sonnet-4-6",
    "claude-haiku-4-5",
    "claude-opus-5",
    "claude-opus-5-5",
    "claude-sonnet-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
    "claude-fable-5",
    "claude-fable-5-1",
    "claude-fable-5-2",
    "claude-mythos-5",
    "claude-mythos-5-1",
    "claude-mythos-5-2",
];
const MODEL_SUGGESTION_EXCLUSIONS: &[&str] = &[
    "claude-sonnet-4-5",
    "claude-opus-5-0",
    "claude-opus-5-1",
    "claude-sonnet-5-0",
];

pub(super) fn suggest_model_name(model: &str) -> Option<&'static str> {
    let model = model.to_ascii_lowercase();
    if model.starts_with("claude-") || strip_extended_context_suffix(&model).is_some() {
        return None;
    }
    if let Some(id) = MODEL_SUGGESTION_IDS
        .iter()
        .copied()
        .find(|id| id.strip_prefix("claude-") == Some(model.as_str()))
    {
        return Some(id);
    }
    let longest = MODEL_SUGGESTION_IDS.iter().map(|id| id.len()).max()? + 2;
    let model_units: Vec<_> = model.encode_utf16().take(longest + 1).collect();
    let Some(last_digit) = model.bytes().rev().find(u8::is_ascii_digit) else {
        return MODEL_SUGGESTION_ALIASES.iter().copied().find(|alias| {
            model.as_bytes().first() == alias.as_bytes().first()
                && model_name_distance(&model_units, alias, 1) == Some(1)
        });
    };
    let (distance, suggestion) = MODEL_SUGGESTION_IDS
        .iter()
        .copied()
        .filter(|id| {
            (!id.starts_with("claude-opus-4-") && !id.starts_with("claude-sonnet-4-"))
                || id.as_bytes().last() == Some(&last_digit)
        })
        .filter_map(|id| Some((model_name_distance(&model_units, id, 2)?, id)))
        .min_by_key(|(distance, _)| *distance)?;
    (!MODEL_SUGGESTION_EXCLUSIONS
        .iter()
        .any(|id| model_name_distance(&model_units, id, distance - 1).is_some()))
    .then_some(suggestion)
}

fn model_name_distance(input: &[u16], candidate: &str, limit: usize) -> Option<usize> {
    if input.len().abs_diff(candidate.len()) > limit {
        return None;
    }
    let mut previous: Vec<_> = (0..=candidate.len()).collect();
    let mut penultimate = previous.clone();
    let mut current = previous.clone();
    let candidate = candidate.as_bytes();
    for (row, &typed) in input.iter().enumerate() {
        current[0] = row + 1;
        for (column, &letter) in candidate.iter().enumerate() {
            let cost = usize::from(typed != u16::from(letter));
            let distance = (previous[column] + cost)
                .min(previous[column + 1] + 1)
                .min(current[column] + 1);
            current[column + 1] = if row > 0
                && column > 0
                && typed == u16::from(candidate[column - 1])
                && input[row - 1] == u16::from(letter)
            {
                distance.min(penultimate[column - 1] + 1)
            } else {
                distance
            };
        }
        std::mem::swap(&mut penultimate, &mut previous);
        std::mem::swap(&mut previous, &mut current);
    }
    let distance = previous[candidate.len()];
    (distance <= limit).then_some(distance)
}

pub(crate) fn known_anthropic_model_id(model: &str) -> bool {
    KNOWN_ANTHROPIC_MODELS.contains(&model)
}

pub(super) const BEDROCK_APPLICATION_PROFILE: &str = ":application-inference-profile/";

pub(crate) fn recognized_request_model(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.contains(BEDROCK_APPLICATION_PROFILE)
        || KNOWN_ANTHROPIC_MODELS
            .iter()
            .copied()
            .chain(["claude-3-5-sonnet", "claude-3-opus"])
            .map(canonical_id)
            .any(|known| {
                model.match_indices(known).any(|(start, _)| {
                    let suffix = &model[start + known.len()..];
                    let version_five = known.split('-').nth(2).is_some_and(|major| major == "5");
                    if !version_five {
                        return true;
                    }
                    let tail = suffix.strip_prefix('-').unwrap_or(suffix);
                    let release = tail
                        .split(|ch: char| !ch.is_ascii_digit())
                        .next()
                        .unwrap_or("");
                    release.is_empty() || suffix.starts_with('-') && release.len() == 8
                })
            })
}

pub(super) fn model_id_family(model: &str) -> Option<&str> {
    let (_, versioned) = model.split_once("claude-")?;
    let family = versioned
        .split('-')
        .find(|part| !part.bytes().all(|byte| byte.is_ascii_digit()))?;
    family_model_environment(family).map(|_| family)
}

pub(super) fn claude_release_id(id: &str) -> Option<&str> {
    let start = id.match_indices("claude-").find_map(|(index, _)| {
        (index == 0 || b"-_.:/".contains(&id.as_bytes()[index - 1])).then_some(index)
    })?;
    let model = strip_extended_context_suffix(&id[start..]).unwrap_or(&id[start..]);
    let without_provider_version = model
        .rsplit_once("-v")
        .filter(|(_, version)| {
            let (major, minor) = version.split_once(':').unwrap_or((version, "0"));
            major.parse::<u32>().is_ok() && minor.parse::<u32>().is_ok()
        })
        .map_or(model, |(base, _)| base);
    let without_vertex_date = without_provider_version
        .rsplit_once('@')
        .filter(|(_, date)| date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit()))
        .map_or(without_provider_version, |(base, _)| base);
    Some(canonical_id(without_vertex_date))
}

pub(super) fn claude_release(id: &str) -> Option<(&str, u32, Option<u32>)> {
    let mut parts = id.strip_prefix("claude-")?.split('-');
    let family = parts.next()?;
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().map(str::parse).transpose().ok()?;
    parts.next().is_none().then_some((family, major, minor))
}

pub(crate) fn canonical_id(model: &str) -> &str {
    let without_window = strip_extended_context_suffix(model).unwrap_or(model);
    without_window
        .rsplit_once('-')
        .filter(|(_, suffix)| suffix.len() == 8 && suffix.bytes().all(|byte| byte.is_ascii_digit()))
        .filter(|(base, _)| base.starts_with("claude-"))
        .map_or(without_window, |(base, _)| base)
}

pub(super) fn model_uses_simple_system_prompt(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let Some(start) = lower.find("claude-") else {
        return false;
    };
    let tail = &lower[start..];
    let tail = tail.split('@').next().unwrap_or(tail);
    let tail = tail.split(':').next().unwrap_or(tail);
    let tail = tail
        .rsplit_once("-v")
        .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
        .map_or(tail, |(base, _)| base);
    let normalized = canonical_id(tail).replace('.', "-");
    let Some((family, major, minor)) = claude_release(&normalized) else {
        return false;
    };
    let version = (major, minor.unwrap_or(0));
    match family {
        "haiku" => version > (4, 5),
        "sonnet" => version > (5, 0),
        "opus" => version > (4, 7),
        _ => false,
    }
}
