use std::io;
use std::path::PathBuf;

use noa_code_anthropic::{valid_bedrock_region, valid_vertex_region};
use serde_json::Value;

use super::{
    AWS_ACCESS_KEY, AWS_CREDENTIALS, AWS_PROFILE, AWS_SECRET_KEY, AWS_SESSION_TOKEN,
    BEDROCK_API_KEY, Changes, Current, GOOGLE_KEY_FILE, Prompts, VERTEX_PROJECT,
};
use crate::providers::{self, gateway_value};
use crate::tui;

pub(super) fn bedrock_location(
    current: &Current,
    prompts: &mut impl Prompts,
    changes: &mut Changes,
) -> io::Result<bool> {
    let profiles = providers::aws_profiles(&current.gateway);
    let mut options: Vec<String> = profiles
        .iter()
        .map(|profile| format!("AWS profile: {profile}"))
        .collect();
    options.extend(
        [
            "Amazon Bedrock API key",
            "Access key and secret",
            "Use credentials already in my environment",
        ]
        .map(str::to_owned),
    );
    let Some(choice) = prompts.choose("How do you authenticate to AWS?", &options, 0)? else {
        return Ok(false);
    };
    let mut chosen: Vec<(&'static str, String)> = Vec::new();
    match choice.checked_sub(profiles.len()) {
        None => chosen.push((AWS_PROFILE, profiles[choice].clone())),
        Some(0) => {
            let Some(key) = non_empty(prompts.ask_secret("Amazon Bedrock API key: ")?) else {
                return Ok(false);
            };
            chosen.push((BEDROCK_API_KEY, key));
        }
        Some(1) => {
            let Some(id) = non_empty(prompts.ask("AWS access key ID", None)?) else {
                return Ok(false);
            };
            let Some(secret) = non_empty(prompts.ask_secret("AWS secret access key: ")?) else {
                return Ok(false);
            };
            chosen.push((AWS_ACCESS_KEY, id));
            chosen.push((AWS_SECRET_KEY, secret));
            let Some(token) = prompts.ask_secret("AWS session token (Enter for none): ")? else {
                return Ok(false);
            };
            if let Some(token) = non_empty(Some(token)) {
                chosen.push((AWS_SESSION_TOKEN, token));
            }
        }
        Some(_) => {}
    }
    for key in AWS_CREDENTIALS {
        let value = chosen
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.clone());
        changes.push((key, value));
    }
    let candidate = current.gateway.with_environment(changes);
    let Some(region) = ask_region(
        prompts,
        "AWS region",
        &providers::bedrock_region_name(&candidate),
        valid_bedrock_region,
    )?
    else {
        return Ok(false);
    };
    changes.push(("AWS_REGION", Some(region)));
    Ok(true)
}

pub(super) fn vertex_location(
    current: &Current,
    prompts: &mut impl Prompts,
    changes: &mut Changes,
) -> io::Result<bool> {
    let options = [
        "Application Default Credentials from gcloud",
        "Service account key file",
        "Use credentials already in my environment",
    ]
    .map(str::to_owned);
    let Some(choice) = prompts.choose("How do you authenticate to Google Cloud?", &options, 0)?
    else {
        return Ok(false);
    };
    let key_file = if choice == 1 {
        let current_file = current.gateway.value(GOOGLE_KEY_FILE);
        loop {
            let Some(answer) = non_empty(prompts.ask("Service account key file", current_file)?)
            else {
                return Ok(false);
            };
            match service_account_file(&answer) {
                Ok(path) => break Some(path.to_string_lossy().into_owned()),
                Err(error) => prompts.say(&error),
            }
        }
    } else {
        None
    };
    changes.push((GOOGLE_KEY_FILE, key_file));
    let project = gateway_value(&current.gateway, VERTEX_PROJECT)
        .or_else(|| gateway_value(&current.gateway, "GOOGLE_CLOUD_PROJECT"))
        .filter(|project| !project.trim().is_empty());
    let Some(project) = non_empty(prompts.ask("Google Cloud project ID", project.as_deref())?)
    else {
        return Ok(false);
    };
    changes.push((VERTEX_PROJECT, Some(project)));
    let Some(region) = ask_region(
        prompts,
        "Region",
        &providers::vertex_region(&current.gateway),
        valid_vertex_region,
    )?
    else {
        return Ok(false);
    };
    changes.push(("CLOUD_ML_REGION", Some(region)));
    Ok(true)
}

fn service_account_file(answer: &str) -> Result<PathBuf, String> {
    let path = match answer.strip_prefix("~/") {
        Some(relative) => std::env::home_dir().unwrap_or_default().join(relative),
        None => PathBuf::from(answer),
    };
    let invalid = || {
        format!(
            "{} is not a readable service account key file.",
            tui::safe_text(answer)
        )
    };
    let path = path.canonicalize().map_err(|_| invalid())?;
    let key: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or_else(invalid)?;
    if key["type"] != "service_account" {
        return Err(invalid());
    }
    Ok(path)
}

fn ask_region(
    prompts: &mut impl Prompts,
    question: &str,
    default: &str,
    valid: impl Fn(&str) -> bool,
) -> io::Result<Option<String>> {
    loop {
        let Some(region) = non_empty(prompts.ask(question, Some(default))?) else {
            return Ok(None);
        };
        if valid(&region) {
            return Ok(Some(region));
        }
        prompts.say(&format!(
            "{} is not a valid region.",
            tui::safe_text(&region)
        ));
    }
}

fn non_empty(answer: Option<String>) -> Option<String> {
    answer
        .map(|answer| answer.trim().to_owned())
        .filter(|answer| !answer.is_empty())
}
