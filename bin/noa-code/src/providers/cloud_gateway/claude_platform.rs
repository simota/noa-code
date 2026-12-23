use noa_code_anthropic::{CloudGatewayProtocol, gateway_headers_authenticate};

use super::aws::bedrock_region;
use super::environment::{
    CLAUDE_AWS, CLAUDE_AWS_API_KEY, CLAUDE_AWS_WORKSPACE, CLAUDE_GOOGLE_CLOUD,
    CLAUDE_GOOGLE_CLOUD_LOCATION, CLAUDE_GOOGLE_CLOUD_PROJECT, CLAUDE_GOOGLE_CLOUD_WORKSPACE,
    GOOGLE_CLOUD_PROJECT,
};
use super::{CloudAuthentication, inherited_credential, non_empty, switched_on};
use crate::providers::ANTHROPIC_AUTH_TOKEN;
use crate::settings::GatewaySettings;

pub(super) fn claude_aws_endpoint(region: &str) -> String {
    format!("https://aws-external-anthropic.{region}.api.aws")
}

pub(super) fn claude_google_cloud_destination(
    config: &GatewaySettings,
) -> Result<(String, CloudGatewayProtocol), String> {
    let project = claude_google_cloud_project(config);
    let workspace = non_empty(config, CLAUDE_GOOGLE_CLOUD_WORKSPACE);
    let location = claude_google_cloud_location(config);
    let skip_auth = switched_on(config, CLAUDE_GOOGLE_CLOUD[2]);
    let custom_base = non_empty(config, CLAUDE_GOOGLE_CLOUD[1]);
    let explicit_base = custom_base.is_some();
    let base = if let Some(base) = custom_base {
        base
    } else {
        let workspace = workspace.as_deref().ok_or_else(|| {
            format!(
                "{CLAUDE_GOOGLE_CLOUD_WORKSPACE} is required for Claude Platform on Google Cloud"
            )
        })?;
        let project = project.as_deref().ok_or_else(|| {
            format!("Set {CLAUDE_GOOGLE_CLOUD_PROJECT} or {GOOGLE_CLOUD_PROJECT} for Claude Platform on Google Cloud")
        })?;
        claude_google_cloud_endpoint(project, &location, workspace)?
    };
    let protocol = CloudGatewayProtocol::ClaudeGoogleCloud {
        project,
        workspace,
        location,
        custom_base: explicit_base,
        skip_auth,
    };
    Ok((base, protocol))
}

pub(super) fn claude_google_cloud_project(config: &GatewaySettings) -> Option<String> {
    non_empty(config, CLAUDE_GOOGLE_CLOUD_PROJECT)
        .or_else(|| non_empty(config, GOOGLE_CLOUD_PROJECT))
}

pub(super) fn claude_google_cloud_location(config: &GatewaySettings) -> String {
    non_empty(config, CLAUDE_GOOGLE_CLOUD_LOCATION).unwrap_or_else(|| "global".into())
}

pub(super) fn claude_google_cloud_endpoint(
    project: &str,
    location: &str,
    workspace: &str,
) -> Result<String, String> {
    for (name, segment) in [
        (CLAUDE_GOOGLE_CLOUD_PROJECT, project),
        (CLAUDE_GOOGLE_CLOUD_LOCATION, location),
        (CLAUDE_GOOGLE_CLOUD_WORKSPACE, workspace),
    ] {
        if !segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(format!(
                "Invalid {name} for Claude Platform on Google Cloud"
            ));
        }
    }
    Ok(format!(
        "https://claude.googleapis.com/v1/projects/{project}/locations/{location}/workspaces/{workspace}/invoke",
    ))
}

pub(super) fn claude_aws_authentication(
    config: &GatewaySettings,
    base: &str,
    workspace: &str,
    delegate_auth: bool,
) -> Result<CloudAuthentication, String> {
    let inherit = matches_claude_aws_launch(base, workspace);
    let credential = |name| inherited_credential(config, name, inherit);
    if delegate_auth {
        return match credential(ANTHROPIC_AUTH_TOKEN) {
            Some(token) => {
                gateway_headers_authenticate("", &token).map_err(|error| error.to_string())?;
                Ok(CloudAuthentication::Bearer(token))
            }
            None => Ok(CloudAuthentication::Gateway),
        };
    }
    if let Some(key) = credential(CLAUDE_AWS_API_KEY) {
        let key = crate::providers::parse_anthropic_api_key(&key)
            .map_err(|_| format!("Invalid {CLAUDE_AWS_API_KEY} header value"))?
            .expect("nonempty Claude Platform on AWS key");
        return Ok(CloudAuthentication::ApiKey(key));
    }
    Err(format!(
        "Set {CLAUDE_AWS_API_KEY} for Claude Platform on AWS or configure {} with {}=1",
        CLAUDE_AWS[1], CLAUDE_AWS[2]
    ))
}

pub(super) fn matches_claude_aws_launch(base: &str, workspace: &str) -> bool {
    let launcher = GatewaySettings::default();
    let launch_workspace = non_empty(&launcher, CLAUDE_AWS_WORKSPACE);
    let launch_base = non_empty(&launcher, CLAUDE_AWS[1]).or_else(|| {
        launch_workspace
            .as_ref()
            .map(|_| claude_aws_endpoint(&bedrock_region(&launcher).name))
    });
    launch_workspace
        .as_deref()
        .is_none_or(|launch| launch.trim() == workspace)
        && launch_base
            .as_deref()
            .is_none_or(|launch| launch.trim_end_matches('/') == base.trim_end_matches('/'))
}
