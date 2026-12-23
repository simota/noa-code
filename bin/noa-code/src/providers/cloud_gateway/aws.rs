use std::path::PathBuf;

use noa_code_anthropic::{
    AWS_CHAIN_ENVIRONMENT, AwsAuthConfig, BedrockRegion, BedrockRegionSource, valid_bedrock_region,
};

use super::environment::{
    AWS_CONFIG_FILE, AWS_PROFILE, AWS_REGION_ENV, AWS_SHARED_CREDENTIALS_FILE, BEDROCK, MANTLE,
};
use super::{non_empty, switched_on, value};
use crate::settings::GatewaySettings;

pub(super) fn aws_auth_config(
    config: &GatewaySettings,
    region: &str,
) -> Result<AwsAuthConfig, String> {
    Ok(AwsAuthConfig {
        environment: AWS_CHAIN_ENVIRONMENT
            .into_iter()
            .filter_map(|key| Some((key.to_owned(), value(config, key)?)))
            .collect(),
        cwd: std::env::current_dir().map_err(|error| error.to_string())?,
        region: region.to_owned(),
        credential_export: config.aws_credential_export.clone(),
        auth_refresh: config.aws_auth_refresh.clone(),
    })
}

pub(crate) fn aws_profiles(config: &GatewaySettings) -> Vec<String> {
    let mut profiles: Vec<String> = Vec::new();
    for (variable, file, shared_config) in [
        (AWS_CONFIG_FILE, "config", true),
        (AWS_SHARED_CREDENTIALS_FILE, "credentials", false),
    ] {
        let Some(contents) = aws_profile_file(config, variable, file) else {
            continue;
        };
        for line in contents.trim_start_matches('\u{feff}').lines() {
            let Some(section) = line
                .trim()
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
                .map(str::trim)
            else {
                continue;
            };
            let name = if shared_config && section != "default" {
                match section.split_once(char::is_whitespace) {
                    Some(("profile", name)) => name.trim(),
                    _ => continue,
                }
            } else {
                section
            };
            if !name.is_empty() && !profiles.iter().any(|known| known == name) {
                profiles.push(name.to_owned());
            }
        }
    }
    profiles
}

pub(crate) fn bedrock_region_name(config: &GatewaySettings) -> String {
    bedrock_region(config).name
}

pub(crate) fn aws_verification(config: &GatewaySettings) -> Result<AwsAuthConfig, String> {
    aws_auth_config(config, &bedrock_region(config).name)
}

pub(super) fn bedrock_also_uses_mantle(config: &GatewaySettings) -> bool {
    non_empty(config, BEDROCK[1]).is_none()
        && !switched_on(config, BEDROCK[2])
        && switched_on(config, MANTLE[0])
        && non_empty(config, MANTLE[1]).is_none()
        && !switched_on(config, MANTLE[2])
}

pub(super) fn bedrock_region(config: &GatewaySettings) -> BedrockRegion {
    if let Some(name) = AWS_REGION_ENV
        .into_iter()
        .filter_map(|key| value(config, key))
        .find(|region| valid_bedrock_region(region))
    {
        return BedrockRegion {
            name,
            source: BedrockRegionSource::Environment,
        };
    }

    let profile = value(config, AWS_PROFILE)
        .filter(|profile| !profile.is_empty())
        .unwrap_or_else(|| "default".into());
    for (variable, file, source) in [
        (
            AWS_SHARED_CREDENTIALS_FILE,
            "credentials",
            BedrockRegionSource::SharedCredentials,
        ),
        (AWS_CONFIG_FILE, "config", BedrockRegionSource::SharedConfig),
    ] {
        if let Some(contents) = aws_profile_file(config, variable, file)
            && let Some(name) = aws_profile_region(
                &contents,
                &profile,
                source == BedrockRegionSource::SharedConfig,
            )
        {
            if valid_bedrock_region(name) {
                return BedrockRegion {
                    name: name.into(),
                    source,
                };
            }
            break;
        }
    }
    BedrockRegion {
        name: "us-east-1".into(),
        source: BedrockRegionSource::Default,
    }
}

fn aws_profile_file(
    config: &GatewaySettings,
    variable: &str,
    default_name: &str,
) -> Option<String> {
    let path = match config
        .value(variable)
        .map(PathBuf::from)
        .or_else(|| std::env::var_os(variable).map(PathBuf::from))
        .filter(|path| !path.as_os_str().is_empty())
    {
        Some(path) => match path.strip_prefix("~") {
            Ok(relative) => std::env::home_dir()?.join(relative),
            Err(_) => path,
        },
        None => std::env::home_dir()?.join(".aws").join(default_name),
    };
    if !path.is_file() {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn aws_profile_region<'a>(
    contents: &'a str,
    profile: &str,
    shared_config: bool,
) -> Option<&'a str> {
    let mut active = false;
    let mut subsection_indent = None;
    let mut region = None;
    for raw in contents.trim_start_matches('\u{feff}').lines() {
        let line = raw
            .split_once(['#', ';'])
            .map_or(raw, |(line, _)| line)
            .trim();
        if line.is_empty() {
            continue;
        }
        if let Some(section) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            let section = section.trim();
            active = if shared_config && section != "default" {
                section
                    .split_once(char::is_whitespace)
                    .is_some_and(|(kind, name)| kind == "profile" && name.trim() == profile)
            } else {
                section == profile
            };
            subsection_indent = None;
        } else if active && let Some((key, value)) = line.split_once('=') {
            let indent = raw.len() - raw.trim_start().len();
            if subsection_indent.is_some_and(|parent| indent > parent) {
                continue;
            }
            let value = value.trim();
            subsection_indent = value.is_empty().then_some(indent);
            if key.trim() == "region" {
                region = Some(value);
            }
        }
    }
    region
}

pub(super) fn region_source_label(source: BedrockRegionSource) -> &'static str {
    match source {
        BedrockRegionSource::Environment => "",
        BedrockRegionSource::SharedCredentials => " (AWS shared credentials file)",
        BedrockRegionSource::SharedConfig => " (AWS shared config file)",
        BedrockRegionSource::Default => " (default)",
    }
}
