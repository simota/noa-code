use std::io;

use super::location::{bedrock_location, vertex_location};
use super::{BEDROCK_API_KEY, Changes, Checks, Current, PINS, Platform, Prompts};
use crate::model_access;
use crate::providers::{self, gateway_value};
use crate::settings::{self, GatewaySettings};

pub(super) async fn configure(
    platform: Platform,
    current: &Current,
    prompts: &mut impl Prompts,
    checks: &impl Checks,
) -> Result<Option<Changes>, String> {
    let io = |error: io::Error| error.to_string();
    let mut changes: Changes = vec![(platform.switch(), Some("1".into()))];
    let located = match platform {
        Platform::Bedrock => bedrock_location(current, prompts, &mut changes).map_err(io)?,
        Platform::Vertex => vertex_location(current, prompts, &mut changes).map_err(io)?,
    };
    if !located {
        return Ok(None);
    }
    let candidate = current.gateway.with_environment(&changes);
    if platform == Platform::Bedrock
        && !gateway_value(&candidate, BEDROCK_API_KEY).is_some_and(|key| !key.trim().is_empty())
    {
        prompts.say("Verifying AWS credentials…");
        checks
            .credentials(&candidate)
            .await
            .map_err(|error| format!("Cannot verify the AWS credentials: {error}"))?;
    }
    prompts.say("Checking which Claude models your account can invoke…");
    for (index, (label, key)) in PINS.into_iter().enumerate() {
        let pinned = current.pins[index].as_deref();
        let mut values = pin_values(platform, &candidate, label, pinned, checks).await?;
        if values.is_empty() {
            prompts.say(&format!(
                "No {label} model is available to this account; the {label} pin is unchanged."
            ));
            continue;
        }
        values.push(None);
        let Some(choice) = choose_pin(prompts, label, pinned, &values).map_err(io)? else {
            return Ok(None);
        };
        changes.push((key, values[choice].clone()));
    }
    Ok(Some(changes))
}

async fn pin_values(
    platform: Platform,
    candidate: &GatewaySettings,
    label: &str,
    pinned: Option<&str>,
    checks: &impl Checks,
) -> Result<Vec<Option<String>>, String> {
    let family = label.to_ascii_lowercase();
    let default = match platform {
        Platform::Bedrock => providers::cloud_gateway_default_model(candidate, &family),
        Platform::Vertex => None,
    }
    .unwrap_or_else(|| settings::model_id(family));
    let mut models: Vec<String> = pinned.map(base_model).into_iter().collect();
    for model in model_access::releases(&default) {
        if !models.contains(&model) {
            models.push(model);
        }
    }
    let invocable = checks.models(candidate, &models).await?;
    let mut values: Vec<Option<String>> = Vec::new();
    for (model, _) in models.iter().zip(&invocable).filter(|(_, ok)| **ok) {
        values.push(Some(model.clone()));
        if settings::has_extended_context_variant(model) {
            values.push(Some(format!("{model}[1m]")));
        }
    }
    Ok(values)
}

fn choose_pin(
    prompts: &mut impl Prompts,
    label: &str,
    pinned: Option<&str>,
    values: &[Option<String>],
) -> io::Result<Option<usize>> {
    let selected = pinned
        .and_then(|pin| {
            values
                .iter()
                .position(|value| value.as_deref() == Some(pin))
        })
        .unwrap_or(0);
    let options: Vec<String> = values
        .iter()
        .enumerate()
        .map(|(position, value)| {
            let text = match value {
                Some(model) => match model.strip_suffix("[1m]") {
                    Some(base) => format!("{base} with 1M context"),
                    None => model.clone(),
                },
                None => "Don't pin".into(),
            };
            if pinned.is_some() && position == selected && value.is_some() {
                format!("{text} (current)")
            } else {
                text
            }
        })
        .collect();
    prompts.choose(&format!("Pin the {label} model"), &options, selected)
}

fn base_model(model: &str) -> String {
    model
        .strip_suffix("[1m]")
        .or_else(|| model.strip_suffix("[1M]"))
        .unwrap_or(model)
        .to_owned()
}
