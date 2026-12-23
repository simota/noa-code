use super::headers;

pub(super) fn expand(source: &str, remote: bool) -> Result<String, String> {
    expand_environment(
        source,
        |variable| remote && covered_remote_variable(variable),
        false,
        |_| None,
        |_| Ok(()),
    )
}

pub(super) fn expand_environment(
    mut source: &str,
    blocked: impl Fn(&str) -> bool,
    redact: bool,
    overrides: impl Fn(&str) -> Option<String>,
    mut missing: impl FnMut(&str) -> Result<(), String>,
) -> Result<String, String> {
    let mut expanded = String::new();
    while let Some((literal, expression)) = source.split_once("${") {
        let Some((expression, tail)) = expression.split_once('}') else {
            return Err("Unclosed MCP environment expression".into());
        };
        let (variable, default) = expression
            .split_once(":-")
            .map_or((expression, None), |(key, default)| (key, Some(default)));
        if let Some(key) = variable.strip_prefix("user_config.") {
            let value =
                overrides(variable).ok_or_else(|| format!("MCP plugin option {key:?} is unset"))?;
            expanded.push_str(literal);
            expanded.push_str(&value);
            source = tail;
            continue;
        }
        if variable.is_empty()
            || !variable
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err("Invalid MCP environment variable name".into());
        }
        expanded.push_str(literal);
        if blocked(variable) {
            source = tail;
            continue;
        }
        let supplied = overrides(variable).or_else(|| std::env::var(variable).ok());
        if let Some(value) = supplied.as_deref() {
            if redact && !value.is_empty() && headers::credential_variable(variable) {
                expanded.push_str("REDACTED");
            } else {
                expanded.push_str(value);
            }
        } else if let Some(default) = default {
            expanded.push_str(default);
        } else {
            missing(variable)?;
            expanded.push_str("${");
            expanded.push_str(variable);
            expanded.push('}');
        }
        source = tail;
    }
    expanded.push_str(source);
    Ok(expanded)
}

pub(super) fn covered_remote_variable(variable: &str) -> bool {
    matches!(
        variable,
        "ANTHROPIC_API_KEY"
            | "ANTHROPIC_AUTH_TOKEN"
            | "ANTHROPIC_CUSTOM_HEADERS"
            | "ANTHROPIC_AWS_API_KEY"
            | "ANTHROPIC_FOUNDRY_API_KEY"
            | "ANTHROPIC_IDENTITY_TOKEN"
            | "ANTHROPIC_IDENTITY_TOKEN_FILE"
            | "CLAUDE_CODE_OAUTH_TOKEN"
            | "CLAUDE_CODE_SESSION_ACCESS_TOKEN"
            | "AWS_ACCESS_KEY_ID"
            | "AWS_SECRET_ACCESS_KEY"
            | "AWS_SESSION_TOKEN"
            | "AWS_BEARER_TOKEN_BEDROCK"
            | "GOOGLE_APPLICATION_CREDENTIALS"
            | "GOOGLE_CLOUD_ACCESS_TOKEN"
            | "OPENAI_API_KEY"
            | "TYPESAFE_API_KEY"
            | "NPM_TOKEN"
            | "NODE_AUTH_TOKEN"
            | "MCP_CLIENT_SECRET"
    ) || ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"]
        .iter()
        .any(|name| name.eq_ignore_ascii_case(variable))
}
