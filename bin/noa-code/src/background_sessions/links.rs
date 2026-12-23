use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use noa_code_agent::SavedSession;
use noa_code_core::Block;
use noa_code_tools::hooks::shell_calls;
use reqwest::Url;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Request {
    origin: String,
    repository: String,
    number: u64,
    merge_request: bool,
}

impl Request {
    pub(super) fn parse(text: &str) -> Option<Self> {
        Self::from_url(&web_url(text)?)
    }

    fn from_url(url: &Url) -> Option<Self> {
        Self::from_known_host(url, "github.com")
    }

    pub(super) fn parse_on_host(text: &str, github_host: &str) -> Option<Self> {
        Self::from_known_host(&web_url(text)?, github_host)
    }

    pub(crate) fn parse_worktree_url(text: &str) -> Option<Self> {
        let url = web_url(text)?;
        Self::from_known_host(&url, url.host_str()?)
    }

    fn from_known_host(url: &Url, github_host: &str) -> Option<Self> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let segments = url.path_segments()?.collect::<Vec<_>>();
        let (repository, number, merge_request) = match &segments[..] {
            [owner, repo, "pull", number, ..]
                if url.host_str() == Some(github_host) && !owner.is_empty() && !repo.is_empty() =>
            {
                (
                    format!("{owner}/{repo}").to_ascii_lowercase(),
                    *number,
                    false,
                )
            }
            _ => {
                let index = segments
                    .windows(2)
                    .rposition(|pair| pair == ["-", "merge_requests"])?;
                let repository = segments.get(..index)?;
                if repository.len() < 2 || repository.contains(&"") {
                    return None;
                }
                (repository.join("/"), *segments.get(index + 2)?, true)
            }
        };
        Some(Self {
            origin: url.origin().ascii_serialization(),
            repository,
            number: number_value(number)?,
            merge_request,
        })
    }

    pub(crate) fn is_merge_request(&self) -> bool {
        self.merge_request
    }

    pub(crate) fn number(&self) -> u64 {
        self.number
    }

    pub(super) fn project_url(&self) -> String {
        format!("{}/{}", self.origin, self.repository)
    }

    pub(crate) fn label(&self) -> String {
        format!(
            "{}{}",
            if self.merge_request { '!' } else { '#' },
            self.number
        )
    }

    pub(crate) fn url(&self) -> String {
        let kind = if self.merge_request {
            "-/merge_requests"
        } else {
            "pull"
        };
        format!("{}/{kind}/{}", self.project_url(), self.number)
    }
}

pub(crate) enum Query {
    Url(Url),
    Request(Request),
    Number(u64),
}

impl Query {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some(number) = text.strip_prefix('#') {
            return number_value(number).map(Self::Number);
        }
        if text.contains(char::is_whitespace) {
            return None;
        }
        let url = web_url(text)?;
        Some(Request::from_url(&url).map_or(Self::Url(url), Self::Request))
    }

    pub(super) fn matches<'a>(
        &self,
        prompt: Option<&'a Prompt>,
        transcript: Option<&'a Transcript>,
        discovered: impl IntoIterator<Item = &'a Request>,
    ) -> bool {
        if let Self::Url(url) = self {
            return prompt.is_some_and(|prompt| prompt.urls.contains(url));
        }
        prompt
            .into_iter()
            .flat_map(|prompt| &prompt.requests)
            .chain(transcript.into_iter().flat_map(|saved| &saved.requests))
            .chain(discovered)
            .any(|linked| match self {
                Self::Request(request) => linked == request,
                Self::Number(number) => linked.number == *number,
                Self::Url(_) => false,
            })
    }
}

#[derive(Clone)]
pub(crate) enum PullRequestFilter {
    Number(u64),
    Url(String),
}

impl PullRequestFilter {
    pub(crate) fn parse(text: &str) -> Result<Self, &'static str> {
        let text = text.trim();
        if let Some(number) = number_value(text.strip_prefix('#').unwrap_or(text)) {
            return Ok(Self::Number(number));
        }
        web_url(text)
            .and_then(|url| pull_request_url(&url))
            .map(|(_, url)| Self::Url(url))
            .ok_or("expected a pull request number or a GitHub, GitLab, or Bitbucket request URL")
    }

    pub(crate) fn matches_url(&self, url: &str) -> bool {
        web_url(url).is_some_and(|url| self.matches_link(&url))
    }

    pub(crate) fn matches_saved(&self, saved: &SavedSession) -> bool {
        crate::sessions::user_tasks(&saved.messages, &saved.task_inputs)
            .iter()
            .map(String::as_str)
            .chain(request_results(saved))
            .flat_map(links)
            .any(|url| self.matches_link(&url))
    }

    fn matches_link(&self, url: &Url) -> bool {
        pull_request_url(url).is_some_and(|(number, url)| match self {
            Self::Number(expected) => number == *expected,
            Self::Url(expected) => url == *expected,
        })
    }
}

fn pull_request_url(url: &Url) -> Option<(u64, String)> {
    let host = url.host_str()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    if let Some(request) = Request::from_known_host(url, host) {
        return Some((request.number(), request.url()));
    }
    let segments: Vec<_> = url.path_segments()?.collect();
    let index = segments
        .iter()
        .rposition(|segment| *segment == "pull-requests")?;
    let repository = &segments[..index];
    let bitbucket = match repository {
        [workspace, repo] => host == "bitbucket.org" && !workspace.is_empty() && !repo.is_empty(),
        [prefix @ .., "projects", key, "repos", repo] => {
            !prefix.contains(&"") && !key.is_empty() && !repo.is_empty()
        }
        _ => false,
    };
    if !bitbucket {
        return None;
    }
    let number = number_value(segments.get(index + 1)?)?;
    Some((
        number,
        format!(
            "{}/{}/pull-requests/{number}",
            url.origin().ascii_serialization(),
            repository.join("/")
        ),
    ))
}

pub(super) struct Prompt {
    pub(super) lowercase: String,
    urls: HashSet<Url>,
    pub(super) requests: HashSet<Request>,
}

impl Prompt {
    pub(super) fn new(text: &str) -> Self {
        let urls: HashSet<_> = links(text).collect();
        let requests = urls.iter().filter_map(Request::from_url).collect();
        Self {
            lowercase: text.to_lowercase(),
            urls,
            requests,
        }
    }
}

pub(super) struct Transcript {
    pub(super) first_prompt: Option<Arc<Prompt>>,
    pub(super) requests: HashSet<Request>,
}

impl Transcript {
    pub(super) fn from_saved(saved: &SavedSession) -> Self {
        let first_prompt = crate::sessions::first_user_task(&saved.messages, &saved.task_inputs)
            .map(|prompt| Arc::new(Prompt::new(prompt)));
        Self {
            first_prompt,
            requests: request_results(saved).flat_map(requests_in).collect(),
        }
    }
}

fn request_results(saved: &SavedSession) -> impl Iterator<Item = &str> {
    let mut calls = HashSet::new();
    saved
        .messages
        .iter()
        .flat_map(|message| &message.blocks)
        .filter_map(move |block| match block {
            Block::ToolCall { id, name, input }
                if matches!(name.as_str(), "Bash" | "bash")
                    && input["command"].as_str().is_some_and(request_command) =>
            {
                calls.insert(id.as_str());
                None
            }
            Block::ToolResult {
                call_id,
                content,
                is_error,
                ..
            } if calls.remove(call_id.as_str()) && !is_error => Some(content.as_str()),
            _ => None,
        })
}

pub(super) fn requests_in(text: &str) -> impl Iterator<Item = Request> + '_ {
    links(text).filter_map(|url| Request::from_url(&url))
}

pub(crate) fn expand_pr_url(source: &str, template: &str) -> Option<String> {
    templated_pr_url(&web_url(source)?, template)
}

fn templated_pr_url(source: &Url, template: &str) -> Option<String> {
    if !source.username().is_empty() || source.password().is_some() {
        return None;
    }
    let segments: Vec<_> = source.path_segments()?.collect();
    let [owner, repo, "pull", number] = segments.strip_suffix(&[""]).unwrap_or(&segments) else {
        return None;
    };
    if owner.is_empty() || repo.is_empty() || number_value(number).is_none() {
        return None;
    }
    let mut expanded = String::new();
    let mut rest = template;
    while let Some((text, placeholder)) = rest.split_once('{') {
        let (key, next) = placeholder.split_once('}')?;
        expanded.push_str(text);
        expanded.push_str(match key {
            "host" => source.host_str()?,
            "owner" => owner,
            "repo" => repo,
            "number" => number,
            "url" => source.as_str(),
            _ => return None,
        });
        rest = next;
    }
    expanded.push_str(rest);
    if expanded
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let target = web_url(&expanded)?;
    (target.username().is_empty() && target.password().is_none()).then(|| target.into())
}

pub(crate) struct RequestResultLink {
    pub(crate) label: String,
    pub(crate) destination: String,
    pub(crate) source_span: Range<usize>,
}

pub(crate) fn tool_result_request_link(text: &str, template: &str) -> Option<RequestResultLink> {
    links_with_spans(text).find_map(|(source_span, url)| {
        let request = Request::from_known_host(&url, url.host_str()?)?;
        let kind = if request.is_merge_request() {
            "MR"
        } else {
            "PR"
        };
        Some(RequestResultLink {
            label: format!("{kind} {}", request.label()),
            destination: templated_pr_url(&url, template).unwrap_or_else(|| url.into()),
            source_span,
        })
    })
}

pub(crate) fn number_value(text: &str) -> Option<u64> {
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|number| *number > 0)
}

fn web_url(text: &str) -> Option<Url> {
    let (scheme, _) = text.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    Url::parse(text).ok()
}

fn links(text: &str) -> impl Iterator<Item = Url> + '_ {
    links_with_spans(text).map(|(_, url)| url)
}

fn links_with_spans(text: &str) -> impl Iterator<Item = (Range<usize>, Url)> + '_ {
    let separator = |character: char| character.is_whitespace() || "<>\"'`".contains(character);
    text.split_inclusive(separator)
        .scan(0, move |offset, token| {
            let start = *offset;
            *offset += token.len();
            Some((start, token.trim_end_matches(separator)))
        })
        .filter_map(|(offset, token)| {
            let (prefix, _) = token.split_once("://")?;
            let scheme = prefix.rsplit(['(', '[', '{', '=', ':']).next()?;
            let index = prefix.len() - scheme.len();
            let link = trim_link(&token[index..]);
            let start = offset + index;
            Some((start..start + link.len(), web_url(link)?))
        })
}

fn trim_link(link: &str) -> &str {
    let link = link.trim_end_matches(['.', ',', ';']);
    let extra = |opening, closing| {
        link.matches(closing)
            .count()
            .saturating_sub(link.matches(opening).count())
    };
    let (mut parens, mut brackets, mut braces) =
        (extra('(', ')'), extra('[', ']'), extra('{', '}'));
    link.trim_end_matches(|character| {
        let count = match character {
            '.' | ',' | ';' => return true,
            ')' => &mut parens,
            ']' => &mut brackets,
            '}' => &mut braces,
            _ => return false,
        };
        if *count == 0 {
            return false;
        }
        *count -= 1;
        true
    })
}

pub(super) fn request_command(command: &str) -> bool {
    let (calls, complete) = shell_calls(command);
    complete
        && calls.iter().any(|call| {
            let [program, group, action, ..] = &call[..] else {
                return false;
            };
            matches!(
                (program.as_str(), group.as_str(), action.as_str()),
                (
                    "gh",
                    "pr",
                    "create" | "edit" | "comment" | "close" | "ready" | "checkout"
                ) | (
                    "glab",
                    "mr",
                    "create"
                        | "update"
                        | "note"
                        | "close"
                        | "reopen"
                        | "approve"
                        | "revoke"
                        | "merge"
                        | "checkout"
                )
            )
        })
}

#[cfg(test)]
mod tests {
    use super::{PullRequestFilter, expand_pr_url, tool_result_request_link};

    #[test]
    fn pr_link_template_uses_the_original_enterprise_path_and_url() {
        let url = "https://git.example/Team/Repo/pull/42?tab=review";
        let template = "https://reviews.example/{host}/{owner}/{repo}/{number}?source={url}";
        assert_eq!(
            expand_pr_url(url, template).as_deref(),
            Some(
                "https://reviews.example/git.example/Team/Repo/42?source=https://git.example/Team/Repo/pull/42?tab=review"
            )
        );
        for source in [
            "https://git.example/Team/Repo/issues/42",
            "https://git.example/Team/Repo/pull/42/files",
            "https://git.example/Team/Repo/pull/0",
        ] {
            assert_eq!(expand_pr_url(source, template), None, "{source}");
        }
        let merge_request = "https://git.example/Team/Repo/-/merge_requests/42";
        assert_eq!(
            tool_result_request_link(merge_request, template)
                .map(|link| (link.label, link.destination)),
            Some(("MR !42".into(), merge_request.into()))
        );
    }

    #[test]
    fn invalid_pr_templates_keep_the_tool_result_link_clickable() {
        let url = "https://github.com/team/repo/pull/9";
        for template in [
            "javascript:{url}",
            "https://reviews.example/{unknown}",
            "https://user@reviews.example/{number}",
            "https://reviews.example/\x1b]8;;{number}",
        ] {
            assert_eq!(expand_pr_url(url, template), None, "{template:?}");
            assert_eq!(
                tool_result_request_link(url, template).map(|link| (link.label, link.destination)),
                Some(("PR #9".into(), url.into()))
            );
        }
    }

    #[test]
    fn pull_request_urls_match_other_views_of_the_same_request() {
        for (target, view) in [
            (
                "https://git.example/Team/Repo/pull/42",
                "https://git.example/team/repo/pull/42/files",
            ),
            (
                "https://gitlab.example/group/subgroup/project/-/merge_requests/42",
                "https://gitlab.example/group/subgroup/project/-/merge_requests/42/diffs#note_1",
            ),
            (
                "https://bitbucket.org/team/project/pull-requests/42",
                "https://bitbucket.org/team/project/pull-requests/42/diff",
            ),
            (
                "https://bitbucket.example/bitbucket/projects/KEY/repos/repo/pull-requests/42",
                "https://bitbucket.example/bitbucket/projects/KEY/repos/repo/pull-requests/42/overview",
            ),
        ] {
            let filter = PullRequestFilter::parse(target).unwrap();
            assert!(filter.matches_url(view), "{view}");
            assert!(!filter.matches_url(&view.replacen("/42", "/43", 1)));
            assert!(PullRequestFilter::parse("42").unwrap().matches_url(view));
        }
        assert!(PullRequestFilter::parse("https://github.com/team/repo/issues/42").is_err());
        assert!(PullRequestFilter::parse("https://name@git.example/team/repo/pull/42").is_err());
    }
}
