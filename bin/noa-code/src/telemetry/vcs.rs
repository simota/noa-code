use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RepositoryIdentity {
    pub(crate) url_full: String,
    pub(crate) owner: Option<String>,
    pub(crate) name: String,
    pub(crate) provider: Option<String>,
}

pub(crate) fn detect(cwd: &Path, home: Option<&Path>) -> Option<RepositoryIdentity> {
    let toplevel = git_output(cwd, &["rev-parse", "--show-toplevel"])?;
    let top_path = PathBuf::from(toplevel.trim());
    if let Some(home) = home {
        let same_as_home = top_path == home
            || top_path
                .canonicalize()
                .ok()
                .zip(home.canonicalize().ok())
                .is_some_and(|(a, b)| a == b);
        if same_as_home {
            return None;
        }
    }
    let remote = git_output(cwd, &["remote", "get-url", "origin"])?;
    parse_remote_url(&remote)
}

fn git_output(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub(crate) fn parse_remote_url(raw: &str) -> Option<RepositoryIdentity> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (host, path) = if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("ssh://"))
        .or_else(|| trimmed.strip_prefix("git://"))
    {
        let (authority, path) = rest.split_once('/')?;
        let host_port = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        let host = strip_port(host_port);
        (host.to_ascii_lowercase(), path)
    } else if !trimmed.starts_with('/')
        && !trimmed.starts_with('.')
        && !trimmed.contains("://")
        && let Some((left, path)) = trimmed.split_once(':')
    {
        let host = left.rsplit_once('@').map_or(left, |(_, host)| host);
        if host.is_empty() || host.contains('/') {
            return None;
        }
        (host.to_ascii_lowercase(), path)
    } else {
        return None;
    };

    if host.is_empty() {
        return None;
    }
    let normalized_host = if host == "ssh.bitbucket.org" {
        "bitbucket.org".to_owned()
    } else {
        host
    };
    let clean_path = path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_matches('/');
    let clean_path = clean_path.strip_suffix(".git").unwrap_or(clean_path);
    let clean_path = clean_path.trim_matches('/');
    if clean_path.is_empty() {
        return None;
    }
    let lower_path = clean_path.to_ascii_lowercase();
    let segments: Vec<&str> = lower_path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let name = (*segments.last()?).to_owned();
    let owner = if segments.len() >= 2 {
        Some(segments[..segments.len() - 1].join("/"))
    } else {
        None
    };
    let url_full = format!("https://{normalized_host}/{}", segments.join("/"));
    let provider = detect_provider(&normalized_host).map(str::to_owned);
    Some(RepositoryIdentity {
        url_full,
        owner,
        name,
        provider,
    })
}

fn strip_port(host_port: &str) -> &str {
    if host_port.starts_with('[') {
        host_port
            .split_once(']')
            .map_or(host_port, |(bracketed, _)| &bracketed[1..])
    } else {
        host_port
            .split_once(':')
            .map_or(host_port, |(host, _)| host)
    }
}

fn detect_provider(host: &str) -> Option<&'static str> {
    if host == "github.com" || host.ends_with(".github.com") || host.contains("github") {
        Some("github")
    } else if host == "gitlab.com" || host.ends_with(".gitlab.com") || host.contains("gitlab") {
        Some("gitlab")
    } else if host == "bitbucket.org"
        || host.ends_with(".bitbucket.org")
        || host.contains("bitbucket")
    {
        Some("bitbucket")
    } else if host == "gitea.com" || host.ends_with(".gitea.com") || host.contains("gitea") {
        Some("gitea")
    } else {
        None
    }
}
