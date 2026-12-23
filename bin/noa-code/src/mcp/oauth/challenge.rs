use reqwest::header::{HeaderMap, WWW_AUTHENTICATE};

use super::MAX_CHALLENGE_VALUE;

#[derive(Default)]
pub(in crate::mcp) struct Challenge {
    pub(super) metadata: Option<String>,
    pub(in crate::mcp) scope: Option<String>,
    pub(super) insufficient_scope: bool,
}

pub(super) fn challenge(headers: &HeaderMap) -> Challenge {
    bearer_challenges(headers)
        .into_iter()
        .find(|challenge| challenge.metadata.is_some() || challenge.scope.is_some())
        .unwrap_or_default()
}

pub(in crate::mcp) fn insufficient_scope(headers: &HeaderMap) -> Option<Challenge> {
    bearer_challenges(headers)
        .into_iter()
        .find(|challenge| challenge.insufficient_scope)
}

fn bearer_challenges(headers: &HeaderMap) -> Vec<Challenge> {
    let mut challenges = Vec::new();
    for header in headers
        .get_all(WWW_AUTHENTICATE)
        .iter()
        .filter_map(|value| value.to_str().ok())
    {
        let mut bearer = None;
        let mut quoted = false;
        let mut escaped = false;
        let fields = header.split(|letter| {
            if escaped {
                escaped = false;
            } else if quoted && letter == '\\' {
                escaped = true;
            } else if letter == '"' {
                quoted = !quoted;
            } else if !quoted && letter == ',' {
                return true;
            }
            false
        });
        for field in fields {
            let field = field.trim();
            let (first, tail) = field.split_once(char::is_whitespace).unwrap_or((field, ""));
            let field = if !first.contains('=') && !tail.trim_start().starts_with('=') {
                challenges.extend(bearer.take());
                bearer = first
                    .eq_ignore_ascii_case("Bearer")
                    .then(Challenge::default);
                tail.trim_start()
            } else {
                field
            };
            if let Some(challenge) = &mut bearer
                && let Some((key, value)) = field.split_once('=')
            {
                let value = value.trim();
                let value = value
                    .strip_prefix('"')
                    .and_then(|value| value.strip_suffix('"'))
                    .unwrap_or(value);
                if value.is_empty()
                    || value.len() > MAX_CHALLENGE_VALUE
                    || value.contains(['"', '\\'])
                {
                    continue;
                }
                match key.trim().to_ascii_lowercase().as_str() {
                    "resource_metadata" if challenge.metadata.is_none() => {
                        challenge.metadata = Some(value.into())
                    }
                    "scope" if challenge.scope.is_none() => challenge.scope = scope_list(value),
                    "error" if value == "insufficient_scope" => challenge.insufficient_scope = true,
                    _ => {}
                }
            }
        }
        challenges.extend(bearer);
    }
    challenges
}

pub(super) fn scope_list(value: &str) -> Option<String> {
    if value.len() > MAX_CHALLENGE_VALUE
        || !value
            .bytes()
            .all(|byte| matches!(byte, b' ' | b'!' | b'#'..=b'[' | b']'..=b'~'))
    {
        return None;
    }
    let scopes = value.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
    (!scopes.is_empty()).then_some(scopes)
}
