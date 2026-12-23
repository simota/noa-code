use noa_code_anthropic::AWS_CHAIN_ENVIRONMENT;

use crate::providers::ANTHROPIC_BASE_URL;

pub(super) const BEDROCK: [&str; 3] = [
    "CLAUDE_CODE_USE_BEDROCK",
    "ANTHROPIC_BEDROCK_BASE_URL",
    "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
];
pub(super) const MANTLE: [&str; 3] = [
    "CLAUDE_CODE_USE_MANTLE",
    "ANTHROPIC_BEDROCK_MANTLE_BASE_URL",
    "CLAUDE_CODE_SKIP_MANTLE_AUTH",
];
pub(super) const VERTEX: [&str; 3] = [
    "CLAUDE_CODE_USE_VERTEX",
    "ANTHROPIC_VERTEX_BASE_URL",
    "CLAUDE_CODE_SKIP_VERTEX_AUTH",
];
pub(super) const FOUNDRY: [&str; 3] = [
    "CLAUDE_CODE_USE_FOUNDRY",
    "ANTHROPIC_FOUNDRY_BASE_URL",
    "CLAUDE_CODE_SKIP_FOUNDRY_AUTH",
];
pub(super) const CLAUDE_AWS: [&str; 3] = [
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "ANTHROPIC_AWS_BASE_URL",
    "CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH",
];
pub(super) const CLAUDE_GOOGLE_CLOUD: [&str; 3] = [
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "ANTHROPIC_GOOGLE_CLOUD_BASE_URL",
    "CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH",
];
pub(super) const CLAUDE_GOOGLE_CLOUD_PROJECT: &str = "ANTHROPIC_GOOGLE_CLOUD_PROJECT";
pub(super) const GOOGLE_CLOUD_PROJECT: &str = "GOOGLE_CLOUD_PROJECT";
pub(in crate::providers) const CLAUDE_GOOGLE_CLOUD_WORKSPACE: &str =
    "ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID";
pub(super) const CLAUDE_GOOGLE_CLOUD_LOCATION: &str = "ANTHROPIC_GOOGLE_CLOUD_LOCATION";
pub(in crate::providers) const CLAUDE_AWS_WORKSPACE: &str = "ANTHROPIC_AWS_WORKSPACE_ID";
pub(super) const CLAUDE_AWS_API_KEY: &str = "ANTHROPIC_AWS_API_KEY";
pub(super) const FOUNDRY_RESOURCE: &str = "ANTHROPIC_FOUNDRY_RESOURCE";
pub(super) const FOUNDRY_API_KEY: &str = "ANTHROPIC_FOUNDRY_API_KEY";
pub(super) const FOUNDRY_AUTH_TOKEN: &str = "ANTHROPIC_FOUNDRY_AUTH_TOKEN";
pub(super) const VERTEX_PROJECT: &str = "ANTHROPIC_VERTEX_PROJECT_ID";
pub(super) const VERTEX_REGION: &str = "CLOUD_ML_REGION";
pub(super) const VERTEX_QUOTA_PROJECT: &str = "GOOGLE_CLOUD_QUOTA_PROJECT";
pub(super) const BEDROCK_PREFIX: &str = "ANTHROPIC_BEDROCK_REGION_PREFIX";
pub(super) const BEDROCK_API_KEY: &str = "AWS_BEARER_TOKEN_BEDROCK";
pub(super) const BEDROCK_SERVICE_TIER: &str = "ANTHROPIC_BEDROCK_SERVICE_TIER";
pub(super) const BEDROCK_SMALL_MODEL_REGION: &str = "ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION";
pub(super) const AWS_REGION_ENV: [&str; 2] = ["AWS_REGION", "AWS_DEFAULT_REGION"];
pub(super) const AWS_PROFILE: &str = "AWS_PROFILE";
pub(super) const AWS_SHARED_CREDENTIALS_FILE: &str = "AWS_SHARED_CREDENTIALS_FILE";
pub(super) const AWS_CONFIG_FILE: &str = "AWS_CONFIG_FILE";
pub(super) const GOOGLE_ADC_COMMAND: &str =
    "exec gcloud auth application-default print-access-token";
pub(super) const GOOGLE_APPLICATION_CREDENTIALS: &str = "GOOGLE_APPLICATION_CREDENTIALS";
const CLOUD_GATEWAY_ENV: &[&str] = &[
    BEDROCK[0],
    BEDROCK[1],
    BEDROCK[2],
    MANTLE[0],
    MANTLE[1],
    MANTLE[2],
    VERTEX[0],
    VERTEX[1],
    VERTEX[2],
    FOUNDRY[0],
    FOUNDRY[1],
    FOUNDRY[2],
    FOUNDRY_RESOURCE,
    FOUNDRY_API_KEY,
    FOUNDRY_AUTH_TOKEN,
    CLAUDE_AWS[0],
    CLAUDE_AWS[1],
    CLAUDE_AWS[2],
    CLAUDE_AWS_WORKSPACE,
    CLAUDE_AWS_API_KEY,
    CLAUDE_GOOGLE_CLOUD[0],
    CLAUDE_GOOGLE_CLOUD[1],
    CLAUDE_GOOGLE_CLOUD[2],
    CLAUDE_GOOGLE_CLOUD_PROJECT,
    GOOGLE_CLOUD_PROJECT,
    CLAUDE_GOOGLE_CLOUD_WORKSPACE,
    CLAUDE_GOOGLE_CLOUD_LOCATION,
    VERTEX_PROJECT,
    VERTEX_REGION,
    VERTEX_QUOTA_PROJECT,
    BEDROCK_PREFIX,
    BEDROCK_API_KEY,
    GOOGLE_APPLICATION_CREDENTIALS,
];
pub(super) const VERTEX_MODEL_REGIONS: &[(&str, &str)] = &[
    ("claude-3-5-haiku", "VERTEX_REGION_CLAUDE_3_5_HAIKU"),
    ("claude-3-5-sonnet", "VERTEX_REGION_CLAUDE_3_5_SONNET"),
    ("claude-3-7-sonnet", "VERTEX_REGION_CLAUDE_3_7_SONNET"),
    ("claude-opus-4", "VERTEX_REGION_CLAUDE_4_0_OPUS"),
    ("claude-sonnet-4", "VERTEX_REGION_CLAUDE_4_0_SONNET"),
    ("claude-opus-4-1", "VERTEX_REGION_CLAUDE_4_1_OPUS"),
    ("claude-opus-4-5", "VERTEX_REGION_CLAUDE_4_5_OPUS"),
    ("claude-sonnet-4-5", "VERTEX_REGION_CLAUDE_4_5_SONNET"),
    ("claude-opus-4-6", "VERTEX_REGION_CLAUDE_4_6_OPUS"),
    ("claude-sonnet-4-6", "VERTEX_REGION_CLAUDE_4_6_SONNET"),
    ("claude-opus-4-7", "VERTEX_REGION_CLAUDE_4_7_OPUS"),
    ("claude-opus-4-8", "VERTEX_REGION_CLAUDE_4_8_OPUS"),
    ("claude-opus-5", "VERTEX_REGION_CLAUDE_5_OPUS"),
    ("claude-sonnet-5", "VERTEX_REGION_CLAUDE_5_SONNET"),
    ("claude-opus-5-5", "VERTEX_REGION_CLAUDE_5_5_OPUS"),
    ("claude-sonnet-5-5", "VERTEX_REGION_CLAUDE_5_5_SONNET"),
    ("claude-fable-5", "VERTEX_REGION_CLAUDE_FABLE_5"),
    ("claude-fable-5-1", "VERTEX_REGION_CLAUDE_FABLE_5_1"),
    ("claude-fable-5-2", "VERTEX_REGION_CLAUDE_FABLE_5_2"),
    ("claude-haiku-4-5", "VERTEX_REGION_CLAUDE_HAIKU_4_5"),
    ("claude-haiku-5-5", "VERTEX_REGION_CLAUDE_HAIKU_5_5"),
];
pub(crate) const GATEWAY_ROUTE_ENV: &[&str] = &[
    ANTHROPIC_BASE_URL,
    BEDROCK[0],
    BEDROCK[1],
    MANTLE[0],
    MANTLE[1],
    VERTEX[0],
    VERTEX[1],
    FOUNDRY[0],
    FOUNDRY[1],
    FOUNDRY_RESOURCE,
    CLAUDE_AWS[0],
    CLAUDE_AWS[1],
    CLAUDE_GOOGLE_CLOUD[0],
    CLAUDE_GOOGLE_CLOUD[1],
];

pub(crate) fn cloud_gateway_environment(key: &str) -> bool {
    CLOUD_GATEWAY_ENV.contains(&key) || live_cloud_environment(key)
}

pub(crate) fn live_cloud_environment(key: &str) -> bool {
    AWS_REGION_ENV.contains(&key)
        || AWS_CHAIN_ENVIRONMENT.contains(&key)
        || matches!(
            key,
            AWS_PROFILE
                | AWS_SHARED_CREDENTIALS_FILE
                | AWS_CONFIG_FILE
                | BEDROCK_SERVICE_TIER
                | BEDROCK_SMALL_MODEL_REGION
        )
        || VERTEX_MODEL_REGIONS
            .iter()
            .any(|(_, variable)| *variable == key)
}
