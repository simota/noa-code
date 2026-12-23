use noa_code_core::{InferenceGeo, TokenUsage};

pub(super) fn builtin_model_id(model: &str) -> Option<&str> {
    let model = match model.split_once("anthropic.") {
        Some(("" | "us." | "eu." | "au." | "jp." | "apac." | "global.", bedrock)) => bedrock
            .strip_suffix("-v1:0")
            .or_else(|| bedrock.strip_suffix("-v1"))
            .unwrap_or(bedrock),
        _ => model,
    };
    let model = match model.rsplit_once('@') {
        Some((base, date)) if date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit()) => {
            base
        }
        _ => model,
    };
    let model = crate::settings::canonical_id(model);
    (list_rates(model, 0).is_some()
        || matches!(
            model,
            "claude-sonnet-4-5"
                | "claude-sonnet-4"
                | "claude-opus-4"
                | "claude-opus-4-1"
                | "claude-3-7-sonnet"
                | "claude-3-5-sonnet"
                | "claude-3-5-haiku"
                | "claude-3-haiku"
        ))
    .then_some(model)
}

pub(super) fn list_price(
    provider: &str,
    model: &str,
    usage: &TokenUsage,
    tokens: [u64; 4],
    prompt: u64,
) -> Option<u128> {
    if provider != "anthropic" {
        return None;
    }
    let [input, output, read, write] = tokens;
    let one_hour = usage.one_hour_cache_write_input_tokens.unwrap_or_default();
    let five_minutes = write.checked_sub(one_hour)?;
    let [input_rate, output_rate, read_rate, write_rate] = list_rates(model, prompt)?;
    // https://platform.claude.com/docs/en/build-with-claude/fast-mode#pricing
    let speed_multiplier = if !usage.fast {
        1
    } else if noa_code_anthropic::supports_fast_mode(model) || model == "claude-opus-4-8" {
        2
    } else {
        return None;
    };
    let standard: u128 = [input, output, read, five_minutes, one_hour]
        .into_iter()
        .zip([
            input_rate,
            output_rate,
            read_rate,
            write_rate,
            input_rate * 2,
        ])
        .map(|(count, rate)| u128::from(count) * u128::from(rate))
        .sum();
    let charge = standard * speed_multiplier;
    // https://platform.claude.com/docs/en/manage-claude/data-residency#pricing
    if usage.inference_geo == Some(InferenceGeo::Us)
        && !matches!(
            crate::settings::canonical_id(model),
            "claude-opus-4-5" | "claude-haiku-4-5"
        )
    {
        Some((charge * 11 + 5) / 10)
    } else {
        Some(charge)
    }
}

fn list_rates(model: &str, prompt: u64) -> Option<[u64; 4]> {
    // Public Claude API rates in nanodollars per token, with five-minute cache writes.
    // https://platform.claude.com/docs/en/about-claude/pricing#model-pricing
    Some(match model {
        "claude-fable-5-2" | "claude-mythos-5-2" => [8000, 40000, 200, 10000],
        "claude-fable-5-1" | "claude-mythos-5-1" => [10000, 50000, 250, 12500],
        "claude-fable-5" | "claude-mythos-5" => [10000, 50000, 1000, 12500],
        "claude-opus-5-5" => [4000, 20000, 200, 5000],
        "claude-opus-5"
        | "claude-opus-4-8"
        | "claude-opus-4-7"
        | "claude-opus-4-6"
        | "claude-opus-4-5"
        | "claude-opus-4-5-20251101" => [5000, 25000, 500, 6250],
        "claude-sonnet-5-5" => [2000, 10000, 100, 2500],
        "claude-sonnet-5" => [2000, 10000, 200, 2500],
        "claude-sonnet-4-6" => [3000, 15000, 300, 3750],
        "claude-haiku-5-5" if prompt > 100_000 => [500, 2500, 50, 625],
        "claude-haiku-5-5" => [100, 500, 10, 125],
        "claude-haiku-4-5" | "claude-haiku-4-5-20251001" => [1000, 5000, 100, 1250],
        _ => return None,
    })
}
