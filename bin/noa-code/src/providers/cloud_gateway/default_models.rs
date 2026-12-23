use super::aws::bedrock_region;
use super::environment::BEDROCK_PREFIX;
use super::{CloudProvider, value};
use crate::settings::GatewaySettings;

pub(crate) fn cloud_gateway_default_model(
    config: &GatewaySettings,
    family: &str,
) -> Option<String> {
    let provider = CloudProvider::configured(config)?;
    if provider == CloudProvider::ClaudeAws {
        let model = match family {
            "opus" => noa_code_anthropic::DEFAULT_MODEL,
            "sonnet" => "claude-sonnet-4-6",
            "haiku" => "claude-haiku-4-5-20251001",
            "fable" => "claude-fable-5-2",
            _ => return None,
        };
        return Some(model.into());
    }
    if provider == CloudProvider::ClaudeGoogleCloud {
        let model = match family {
            "opus" => noa_code_anthropic::DEFAULT_MODEL,
            "sonnet" => "claude-sonnet-5-5",
            "haiku" => "claude-haiku-4-5-20251001",
            "fable" => "claude-fable-5-2",
            _ => return None,
        };
        return Some(model.into());
    }
    if provider == CloudProvider::Mantle {
        let model = match family {
            "opus" => "claude-opus-5-5",
            "sonnet" => "claude-sonnet-5",
            "haiku" => "claude-haiku-4-5",
            _ => return None,
        };
        return Some(format!("anthropic.{model}"));
    }
    if provider != CloudProvider::Bedrock {
        return None;
    }
    let region = bedrock_region(config).name;
    let prefix = if region.starts_with("us-gov-") {
        "us-gov".to_owned()
    } else {
        value(config, BEDROCK_PREFIX)
            .filter(|prefix| {
                matches!(
                    prefix.as_str(),
                    "us" | "eu" | "apac" | "jp" | "au" | "global"
                )
            })
            .unwrap_or_else(|| {
                match region.split('-').next().unwrap_or_default() {
                    "eu" => "eu",
                    "ap" if region.starts_with("ap-northeast-1") => "jp",
                    "ap" if region.starts_with("ap-southeast-2") => "au",
                    "ap" => "apac",
                    _ => "us",
                }
                .into()
            })
    };
    let suffix = match family {
        "opus" => "claude-opus-5-5",
        "sonnet" => "claude-sonnet-4-5-20250929-v1:0",
        "haiku" => "claude-haiku-4-5-20251001-v1:0",
        _ => return None,
    };
    Some(format!("{prefix}.anthropic.{suffix}"))
}
