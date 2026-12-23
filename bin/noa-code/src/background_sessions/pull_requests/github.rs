use std::ffi::OsStr;
use std::path::Path;
use std::process::Stdio;

use noa_code_tools::PermissionRules;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, Request, Url};
use serde_json::{Value, json};
use tokio::process::Command;

use super::{BranchIndicator, CurrentBranch, Forge, LOOKUP_TIMEOUT, run, view_command};

const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const TOKEN_VARIABLES: [&str; 4] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];
const QUERY: &str = "
    query BranchPullRequest($owner: String!, $name: String!, $ref: String!) {
        repository(owner: $owner, name: $name) {
            ref(qualifiedName: $ref) {
                associatedPullRequests(first: 1, states: [OPEN], orderBy: {field: UPDATED_AT, direction: DESC}) {
                    nodes {
                        url
                        state
                        headRefName
                        headRepository { name }
                        headRepositoryOwner { login }
                        isDraft
                        reviewDecision
                    }
                }
            }
        }
    }
";

struct Api {
    endpoint: Url,
    authorization: HeaderValue,
}

impl Api {
    fn from_environment(
        host: &str,
        configured_host: Option<&str>,
        read: impl Fn(&str) -> Option<String>,
    ) -> Option<Self> {
        let (endpoint, variables) = if host == "github.com" {
            (
                "https://api.github.com/graphql".to_owned(),
                ["GH_TOKEN", "GITHUB_TOKEN"],
            )
        } else if configured_host.is_some_and(|configured| configured.eq_ignore_ascii_case(host)) {
            let endpoint = if host.ends_with(".ghe.com") {
                format!("https://api.{host}/graphql")
            } else {
                format!("https://{host}/api/graphql")
            };
            (endpoint, ["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"])
        } else {
            return None;
        };
        let endpoint = Url::parse(&endpoint).ok()?;
        let token = variables
            .into_iter()
            .filter_map(read)
            .find(|candidate| !candidate.trim().is_empty())?;
        let mut authorization = HeaderValue::from_str(&format!("Bearer {}", token.trim())).ok()?;
        authorization.set_sensitive(true);
        Some(Self {
            endpoint,
            authorization,
        })
    }

    fn request(&self, http: &Client, branch: &CurrentBranch) -> Option<Request> {
        let project = Url::parse(&branch.project).ok()?;
        let mut parts = project.path_segments()?;
        let (owner, name) = (parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        http.post(self.endpoint.clone())
            .header(AUTHORIZATION, self.authorization.clone())
            .json(&json!({
                "query": QUERY,
                "variables": {
                    "owner": owner,
                    "name": name,
                    "ref": format!("refs/heads/{}", branch.remote),
                }
            }))
            .build()
            .ok()
    }
}

pub(super) fn auth_args(host: &str) -> [&str; 5] {
    ["auth", "token", "--hostname", host, "--no-refresh"]
}

pub(super) async fn has_saved_auth(cwd: &Path, host: &str, rules: &PermissionRules) -> bool {
    let Some(mut command) = view_command(
        Forge::GitHub,
        OsStr::new("gh"),
        cwd,
        auth_args(host).to_vec(),
        rules,
    ) else {
        return false;
    };
    configure_view(&mut command, host, true);
    command.stdout(Stdio::null()).stderr(Stdio::null());
    run(command)
        .await
        .is_ok_and(|output| output.status.success())
}

pub(super) fn configure_view(command: &mut Command, host: &str, saved_auth: bool) {
    command
        .env("GH_HOST", host)
        .env("GH_TELEMETRY", "0")
        .env_remove("GH_REPO");
    if saved_auth {
        for key in TOKEN_VARIABLES {
            command.env_remove(key);
        }
    }
}

pub(super) async fn lookup(branch: &CurrentBranch) -> Option<BranchIndicator> {
    let configured_host = std::env::var("GH_HOST").ok();
    let Some(api) = Api::from_environment(&branch.host, configured_host.as_deref(), |key| {
        std::env::var(key).ok()
    }) else {
        return Some(BranchIndicator::InstallGh);
    };
    let http = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(LOOKUP_TIMEOUT)
        .user_agent("noa-code")
        .build()
        .ok()?;
    let mut response = http.execute(api.request(&http, branch)?).await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let result = serde_json::from_slice(&body).ok()?;
    indicator(branch, &result)
}

fn indicator(branch: &CurrentBranch, result: &Value) -> Option<BranchIndicator> {
    result["data"]["repository"]["ref"]["associatedPullRequests"]["nodes"]
        .as_array()?
        .iter()
        .find_map(|pull| branch.request_indicator(Forge::GitHub, pull))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fork_branch() -> CurrentBranch {
        CurrentBranch {
            local: "feature".into(),
            remote: "team/feature".into(),
            host: "github.com".into(),
            project: "https://github.com/fork-owner/app".into(),
            known_forge: Some(Forge::GitHub),
        }
    }

    #[test]
    fn github_api_requests_the_tracked_fork_ref_with_the_preferred_environment_token() {
        let api =
            Api::from_environment("github.com", Some("other.example.test"), |key| match key {
                "GH_TOKEN" => Some("fixture-primary".into()),
                "GITHUB_TOKEN" => Some("fixture-secondary".into()),
                _ => None,
            })
            .unwrap();
        let request = api.request(&Client::new(), &fork_branch()).unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(request.url().as_str(), "https://api.github.com/graphql");
        assert!(request.headers()[AUTHORIZATION].is_sensitive());
        assert!(request.headers()[AUTHORIZATION] == "Bearer fixture-primary");
        let payload: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(
            payload["variables"],
            json!({"owner":"fork-owner","name":"app","ref":"refs/heads/team/feature"})
        );
    }

    #[test]
    fn github_api_uses_the_secondary_public_token_when_the_primary_is_empty() {
        let api = Api::from_environment("github.com", None, |key| match key {
            "GH_TOKEN" => Some(" ".into()),
            "GITHUB_TOKEN" => Some("fixture-secondary".into()),
            _ => None,
        })
        .unwrap();
        assert!(api.authorization == "Bearer fixture-secondary");
    }

    #[test]
    fn github_api_sends_enterprise_tokens_only_to_the_configured_host() {
        let read = |key: &str| match key {
            "GH_TOKEN" => Some("fixture-public".into()),
            "GITHUB_ENTERPRISE_TOKEN" => Some("fixture-enterprise".into()),
            _ => None,
        };
        let configured = Some("GitHub.Example.Test");
        let api = Api::from_environment("github.example.test", configured, read).unwrap();
        assert_eq!(
            api.endpoint.as_str(),
            "https://github.example.test/api/graphql"
        );
        assert!(api.authorization == "Bearer fixture-enterprise");
        assert!(Api::from_environment("unrelated.example.test", configured, read).is_none());
        let cloud = Api::from_environment("team.ghe.com", Some("team.ghe.com"), read).unwrap();
        assert_eq!(cloud.endpoint.as_str(), "https://api.team.ghe.com/graphql");
    }

    #[test]
    fn github_api_displays_a_forks_open_pull_request_in_its_upstream_repository() {
        let result = json!({"data":{"repository":{"ref":{"associatedPullRequests":{"nodes":[
            {
                "url":"https://github.com/team/app/pull/42",
                "state":"OPEN",
                "headRefName":"team/feature",
                "headRepository":{"name":"app"},
                "headRepositoryOwner":{"login":"fork-owner"},
                "isDraft":false,
                "reviewDecision":"APPROVED"
            }
        ]}}}}});
        let Some(BranchIndicator::Request(status)) = indicator(&fork_branch(), &result) else {
            panic!("expected the open pull request from the tracked fork");
        };
        assert_eq!(status.branch, "feature");
        assert_eq!(
            status.fields(),
            &json!({"number":42,"url":"https://github.com/team/app/pull/42","review_state":"approved"})
        );
    }

    #[test]
    fn github_api_rejects_a_pull_request_from_a_different_fork() {
        let result = json!({"data":{"repository":{"ref":{"associatedPullRequests":{"nodes":[
            {
                "url":"https://github.com/team/app/pull/42",
                "state":"OPEN",
                "headRefName":"team/feature",
                "headRepository":{"name":"app"},
                "headRepositoryOwner":{"login":"unrelated"},
                "reviewDecision":null
            }
        ]}}}}});
        assert!(indicator(&fork_branch(), &result).is_none());
    }
}
