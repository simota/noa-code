use super::Difficulty;
use crate::private_config;
use crate::providers::{Backend, requires_explicit_model};
use crate::settings::Settings;
use serde_json::Value;

struct Score<'a> {
    model: &'a str,
    passed: u64,
    cost: f64,
    time: f64,
}

impl Score<'_> {
    fn better_than(&self, other: &Self) -> bool {
        self.passed > other.passed
            || (self.passed == other.passed && (self.cost, self.time) < (other.cost, other.time))
    }
}

fn choose<'a>(data: &'a Value, baseline: &str, allowed: impl Fn(&str) -> bool) -> Option<&'a str> {
    let premium = match data.get("speed_premium_pct") {
        None => 0,
        Some(value) => value.as_u64().filter(|n| *n <= 100)?,
    };
    let trials = data["trials"].as_u64()?;
    let tasks = data["tasks"].as_array()?;
    let attempts = trials.checked_mul(tasks.len() as u64)?;
    let models = data["models"].as_object()?;
    if trials < 3 || tasks.is_empty() || models.len() < 2 {
        return None;
    }
    let mut scores = Vec::new();
    for (model, row) in models {
        if model.is_empty()
            || model.len() > 160
            || !model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
            || requires_explicit_model(model)
            || !allowed(model)
        {
            continue;
        }
        let passed = row["passed"].as_u64()?;
        let time = row["mean_ms"].as_f64()?;
        let cost = if passed == 0 {
            f64::INFINITY
        } else {
            row["usd_per_success"].as_f64()?
        };
        if passed > attempts || time <= 0.0 || cost <= 0.0 {
            return None;
        }
        scores.push(Score {
            model,
            passed,
            time,
            cost,
        });
    }
    let base = scores.iter().find(|score| score.model == baseline)?;
    let mut best = base;
    for score in &scores {
        if score.better_than(best) {
            best = score;
        }
    }
    let cheapest = best;
    if best.passed == 0 {
        best = base;
    } else if premium > 0 {
        let ceiling = cheapest.cost * (1.0 + premium as f64 / 100.0);
        for score in &scores {
            if score.passed == cheapest.passed
                && score.cost <= ceiling
                && ((score.time, score.cost) < (best.time, best.cost)
                    || (score.time, score.cost) == (best.time, best.cost)
                        && score.model == baseline)
            {
                best = score;
            }
        }
        eprintln!(
            "Measured routing: fastest at top success rate within {premium}% of ${:.6}/success",
            cheapest.cost
        );
    }
    for score in &scores {
        let cost = if score.passed == 0 {
            "n/a".into()
        } else {
            format!("${:.6}", score.cost)
        };
        eprintln!(
            "Measured routing: {} {}/{} passed, {:.1} ms mean, {cost}/success",
            score.model, score.passed, attempts, score.time
        );
    }
    let reason = if best.passed == 0 {
        "no successful trials"
    } else if best.model == baseline {
        "no eligible improvement"
    } else if best.passed > base.passed {
        "higher success rate"
    } else if best.cost < base.cost {
        "lower cost per success"
    } else {
        "lower mean latency"
    };
    eprintln!("Measured routing: {baseline} -> {} ({reason})", best.model);
    Some(best.model)
}

pub(super) fn select(
    level: Difficulty,
    backend: Backend,
    effort: &str,
    baseline: &str,
    settings: &Settings,
    matches_effort: impl Fn(&str) -> bool,
) -> Option<String> {
    let path = private_config::directory()?.join(format!(
        "routing-{}-{}.json",
        backend.name(),
        level.label()
    ));
    let raw = match private_config::read(&path) {
        Ok(content) => content?,
        Err(_) => {
            eprintln!("Measured routing: cannot read private profile, keeping default");
            return None;
        }
    };
    let data: Value = serde_json::from_str(&raw).unwrap_or_default();
    if data["schema_version"] == 1
        && data["provider"] == backend.name()
        && data["level"] == level.label()
        && data["effort"] == effort
        && let Some(model) = choose(&data, baseline, |name| {
            (backend == Backend::Openai
                || settings
                    .launch_model_with_restriction(name, |_, _| {})
                    .is_ok_and(|resolved| resolved == name))
                && (name == baseline || matches_effort(name))
        })
    {
        return Some(model.to_owned());
    }
    eprintln!("Measured routing: insufficient or incompatible results, keeping default");
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn speed_premium_is_relative_to_cheapest_top_success_model() {
        let mut data = json!({"tasks":["repair"], "trials":3, "models":{
            "base":{"passed":3,"mean_ms":80,"usd_per_success":0.2},
            "cheap":{"passed":3,"mean_ms":100,"usd_per_success":0.1},
            "fast":{"passed":3,"mean_ms":70,"usd_per_success":0.125},
            "expensive":{"passed":3,"mean_ms":50,"usd_per_success":0.126},
            "unreliable":{"passed":2,"mean_ms":10,"usd_per_success":0.01}
        }});
        assert_eq!(choose(&data, "base", |_| true), Some("cheap"));
        data["speed_premium_pct"] = json!(25);
        assert_eq!(choose(&data, "base", |_| true), Some("fast"));
        assert_eq!(choose(&data, "base", |name| name != "fast"), Some("cheap"));
        data["speed_premium_pct"] = json!(101);
        assert_eq!(choose(&data, "base", |_| true), None);
    }

    #[test]
    fn no_success_keeps_baseline_even_if_other_failures_are_faster() {
        let data = json!({"tasks":["repair"],"trials":3,"models":{
            "base":{"passed":0,"mean_ms":80},
            "fast":{"passed":0,"mean_ms":10}
        }});
        assert_eq!(choose(&data, "base", |_| true), Some("base"));
    }
}
