use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::Output;

use noa_code_tools::PermissionRules;
use serde_json::Value;

use super::super::links::Request;
use super::branch_watch::{BranchIndicator, BranchStatus, branch_status_fields};
use super::lookup::{git_output, run, view_allowed, view_args, view_command};
use super::{Forge, GH_AUTH_REQUIRED_EXIT_CODE, github};
use crate::worktree;

#[derive(PartialEq, Eq)]
pub(super) struct CurrentBranch {
    pub(super) local: String,
    pub(super) remote: String,
    pub(super) host: String,
    pub(super) project: String,
    pub(super) known_forge: Option<Forge>,
}

impl CurrentBranch {
    pub(super) async fn read(cwd: &Path) -> Option<Self> {
        let reference = git_output(cwd, &["symbolic-ref", "--quiet", "HEAD"]).await?;
        let local = reference.strip_prefix("refs/heads/")?;
        let upstream = git_output(
            cwd,
            &["for-each-ref", "--format=%(push:remotename)%00%(push:remoteref)%00%(upstream:remotename)%00%(upstream:remoteref)", &reference],
        ).await.unwrap_or_default();
        let mut fields = upstream.split('\0');
        let remote_pair = |(remote, _): &(&str, &str)| !matches!(*remote, "" | ".");
        let push = fields.next().zip(fields.next()).filter(remote_pair);
        let upstream = fields.next().zip(fields.next()).filter(remote_pair);
        let configured = push
            .filter(|(_, head)| head.starts_with("refs/heads/"))
            .or(upstream)
            .or(push);
        let (remote_name, remote_head) = configured.unwrap_or(("origin", ""));
        let url = match Self::remote_url(cwd, remote_name).await {
            Some(url) => url,
            None if configured.is_none() => {
                let sole_remote = git_output(cwd, &["remote"]).await?;
                Self::remote_url(cwd, &sole_remote).await?
            }
            None => return None,
        };
        let (host, path) = worktree::remote_host_and_path(&url)?;
        let repository = path.trim_matches('/').trim_end_matches(".git");
        let repository_parts = repository.split('/').count();
        if repository_parts < 2
            || repository.split('/').any(|part| {
                matches!(part, "" | "." | "..")
                    || part.contains(['?', '#', '\\'])
                    || part.contains(char::is_whitespace)
            })
        {
            return None;
        }
        let origin = reqwest::Url::parse(&url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .map_or_else(
                || format!("https://{host}"),
                |url| url.origin().ascii_serialization(),
            );
        let known_forge = if host == "github.com"
            || std::env::var("GH_HOST").is_ok_and(|value| value.eq_ignore_ascii_case(&host))
        {
            Some(Forge::GitHub)
        } else if host == "gitlab.com" || repository_parts > 2 {
            Some(Forge::GitLab)
        } else {
            None
        };
        Some(Self {
            local: local.to_owned(),
            remote: remote_head
                .strip_prefix("refs/heads/")
                .unwrap_or(local)
                .to_owned(),
            host,
            project: format!("{origin}/{repository}"),
            known_forge,
        })
    }

    async fn remote_url(cwd: &Path, remote: &str) -> Option<String> {
        let key = format!("remote.{remote}.url");
        git_output(cwd, &["config", "--local", "--no-includes", "--get", &key]).await
    }

    fn args(&self, forge: Forge) -> Vec<&str> {
        match forge {
            Forge::GitHub => vec![
                "pr",
                "view",
                "--json",
                "url,state,headRefName,headRepository,headRepositoryOwner,isDraft,reviewDecision",
            ],
            Forge::GitLab => view_args(
                vec!["mr", "view", "--output", "json"],
                Some(&self.remote),
                Some(&self.project),
            ),
        }
    }

    pub(super) fn allowed_forges(&self, rules: &PermissionRules) -> Vec<Forge> {
        self.known_forge
            .as_ref()
            .map(std::slice::from_ref)
            .unwrap_or(&[Forge::GitHub, Forge::GitLab])
            .iter()
            .copied()
            .filter(|&forge| {
                view_allowed(forge, &self.args(forge), rules)
                    && (forge != Forge::GitHub
                        || self.known_forge.is_some()
                        || view_allowed(forge, &github::auth_args(&self.host), rules))
            })
            .collect()
    }

    pub(super) async fn lookup(
        &self,
        cwd: &Path,
        rules: &PermissionRules,
        forges: &[Forge],
    ) -> Option<BranchIndicator> {
        let forge = if forges.contains(&Forge::GitHub)
            && (self.known_forge.is_some() || github::has_saved_auth(cwd, &self.host, rules).await)
        {
            Forge::GitHub
        } else if forges.contains(&Forge::GitLab) {
            Forge::GitLab
        } else {
            return None;
        };
        let known_github = self.known_forge == Some(Forge::GitHub);
        let mut command = view_command(
            forge,
            OsStr::new(forge.program()),
            cwd,
            self.args(forge),
            rules,
        )?;
        match forge {
            Forge::GitHub => github::configure_view(&mut command, &self.host, !known_github),
            Forge::GitLab => {
                for key in [
                    "GITLAB_TOKEN",
                    "GITLAB_ACCESS_TOKEN",
                    "OAUTH_TOKEN",
                    "CI_JOB_TOKEN",
                ] {
                    command.env_remove(key);
                }
            }
        }
        let output = match run(command).await {
            Ok(output) if output.status.success() => output,
            Ok(output) if known_github && github_auth_required(&output) => {
                return Some(BranchIndicator::LoginToGitHub);
            }
            Err(error) if known_github && error.kind() == io::ErrorKind::NotFound => {
                return github::lookup(self).await;
            }
            _ => return None,
        };
        let result: Value = serde_json::from_slice(&output.stdout).ok()?;
        self.request_indicator(forge, &result)
    }

    pub(super) fn request_indicator(
        &self,
        forge: Forge,
        result: &Value,
    ) -> Option<BranchIndicator> {
        let fields =
            branch_status_fields(forge, &self.host, &self.remote, result).or_else(|| {
                (forge == Forge::GitHub && self.local != self.remote)
                    .then(|| branch_status_fields(forge, &self.host, &self.local, result))
                    .flatten()
            })?;
        let source_url = result[match forge {
            Forge::GitHub => "url",
            Forge::GitLab => "web_url",
        }]
        .as_str()?;
        self.matches_repository(forge, &fields, result).then(|| {
            BranchIndicator::Request(BranchStatus {
                branch: self.local.clone(),
                fields,
                source_url: source_url.to_owned(),
            })
        })
    }

    pub(super) fn matches_repository(&self, forge: Forge, fields: &Value, result: &Value) -> bool {
        let Ok(project) = reqwest::Url::parse(&self.project) else {
            return false;
        };
        if forge == Forge::GitHub
            && let (Some(owner), Some(name)) = (
                result["headRepositoryOwner"]["login"].as_str(),
                result["headRepository"]["name"].as_str(),
            )
        {
            return project
                .path()
                .eq_ignore_ascii_case(&format!("/{owner}/{name}"));
        }
        let Some(request) = fields["url"]
            .as_str()
            .and_then(|url| Request::parse_on_host(url, &self.host))
        else {
            return false;
        };
        let Ok(target) = reqwest::Url::parse(&request.project_url()) else {
            return false;
        };
        match forge {
            Forge::GitHub => project.path().eq_ignore_ascii_case(target.path()),
            Forge::GitLab => project.path() == target.path(),
        }
    }
}

fn github_auth_required(output: &Output) -> bool {
    output.status.code() == Some(GH_AUTH_REQUIRED_EXIT_CODE)
        || output.stderr.starts_with(b"HTTP 401:")
            && output
                .stderr
                .split(|byte| *byte == b'\n')
                .any(|line| line.starts_with(b"Try authenticating with:  gh auth login"))
}
