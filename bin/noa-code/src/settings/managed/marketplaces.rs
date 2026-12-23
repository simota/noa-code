use std::path::Path;

use noa_code_tools::MarketplacePattern;
use reqwest::Url;
use serde_json::{Map, Value};

#[derive(Clone, Default)]
pub(super) struct MarketplacePolicy {
    allowed: Option<Vec<SourceRule>>,
    blocked: Vec<SourceRule>,
}

impl MarketplacePolicy {
    pub(super) fn add(&mut self, layer: &Map<String, Value>) {
        match layer
            .get("strictKnownMarketplaces")
            .or_else(|| layer.get("allowedMarketplaces"))
        {
            Some(Value::Array(entries)) => self
                .allowed
                .get_or_insert_with(Vec::new)
                .extend(entries.iter().filter_map(SourceRule::parse)),
            Some(Value::Null) => self.allowed = None,
            Some(_) => self.allowed = Some(Vec::new()),
            None => {}
        }
        match layer.get("blockedMarketplaces") {
            Some(Value::Array(entries)) => self
                .blocked
                .extend(entries.iter().filter_map(SourceRule::parse)),
            Some(_) => self.blocked.clear(),
            None => {}
        }
    }

    pub(super) fn restriction(&self, source: Option<&Value>) -> Option<&'static str> {
        let Some(source) = source.filter(|source| source["source"].is_string()) else {
            return if self.allowed.is_some() {
                Some("is not in the allowed marketplace list")
            } else if self
                .blocked
                .iter()
                .any(|rule| !matches!(rule, SourceRule::SkillsDirectory))
            {
                Some("has no recorded source to check against enterprise policy")
            } else {
                None
            };
        };
        let canonical = (self.allowed.is_some() || !self.blocked.is_empty())
            .then(|| canonical_local_path(source))
            .flatten();
        self.source_restriction(source, canonical.as_deref())
    }

    pub(super) fn source_restriction(
        &self,
        source: &Value,
        canonical: Option<&str>,
    ) -> Option<&'static str> {
        if self
            .blocked
            .iter()
            .any(|rule| rule.matches(source, canonical, true))
        {
            Some("is blocked by enterprise policy")
        } else if self.allowed.as_ref().is_some_and(|rules| {
            !rules
                .iter()
                .any(|rule| rule.matches(source, canonical, false))
        }) {
            Some("is not in the allowed marketplace list")
        } else {
            None
        }
    }

    pub(super) fn matches_strict_allowlist(&self, source: &Value) -> bool {
        if !source["source"].is_string() {
            return false;
        }
        let canonical = canonical_local_path(source);
        if self
            .blocked
            .iter()
            .any(|rule| rule.matches(source, canonical.as_deref(), true))
        {
            return false;
        }
        self.allowed.as_ref().is_some_and(|rules| {
            rules
                .iter()
                .any(|rule| rule.matches(source, canonical.as_deref(), false))
        })
    }

    pub(super) fn explicitly_allows_skill_grants(
        &self,
        source: &Value,
        canonical: Option<&str>,
    ) -> bool {
        self.allowed.as_ref().is_some_and(|rules| {
            rules.iter().any(|rule| match rule {
                SourceRule::GitHub { pin, .. }
                    if !same_optional(source, "path", pin.manifest.as_deref()) =>
                {
                    false
                }
                SourceRule::Local { .. } if canonical.is_none() => false,
                SourceRule::GitHub { .. }
                | SourceRule::Git { .. }
                | SourceRule::Hosted(_)
                | SourceRule::Local { .. } => rule.matches(source, canonical, false),
                SourceRule::HostPattern(_)
                | SourceRule::PathPattern(_)
                | SourceRule::SkillsDirectory => false,
            })
        })
    }
}

#[derive(Clone)]
enum SourceRule {
    GitHub {
        repository: String,
        owner_wildcard: bool,
        pin: GitPin,
    },
    Git {
        url: String,
        pin: GitPin,
    },
    Hosted(String),
    Local {
        kind: String,
        path: String,
    },
    HostPattern(MarketplacePattern),
    PathPattern(MarketplacePattern),
    SkillsDirectory,
}

#[derive(Clone)]
struct GitPin {
    reference: Option<String>,
    manifest: Option<String>,
}

impl GitPin {
    fn parse(entry: &Value) -> Option<Self> {
        fn optional_string(entry: &Value, key: &str) -> Option<Option<String>> {
            match entry.get(key) {
                None => Some(None),
                Some(value) => Some(Some(value.as_str()?.to_owned())),
            }
        }
        Some(Self {
            reference: optional_string(entry, "ref")?,
            manifest: optional_string(entry, "path")?,
        })
    }

    fn matches(&self, source: &Value, blocked: bool, owner_wildcard: bool) -> bool {
        (blocked && self.reference.is_none()
            || same_optional(source, "ref", self.reference.as_deref()))
            && ((blocked || owner_wildcard) && self.manifest.is_none()
                || same_optional(source, "path", self.manifest.as_deref()))
    }
}

fn same_optional(source: &Value, key: &str, expected: Option<&str>) -> bool {
    match (source.get(key), expected) {
        (None, None) => true,
        (Some(value), Some(expected)) => value == expected,
        _ => false,
    }
}

impl SourceRule {
    fn parse(entry: &Value) -> Option<Self> {
        let kind = entry["source"].as_str()?;
        Some(match kind {
            "github" => {
                let repository = entry["repo"].as_str()?;
                let (owner, name) = repository.split_once('/')?;
                let slug = |name: &str| {
                    !name.is_empty()
                        && name
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
                };
                if !slug(owner) || !(name == "*" || slug(name) && !matches!(name, "." | "..")) {
                    return None;
                }
                Self::GitHub {
                    repository: repository.to_owned(),
                    owner_wildcard: name == "*",
                    pin: GitPin::parse(entry)?,
                }
            }
            "git" => Self::Git {
                url: entry["url"].as_str()?.to_owned(),
                pin: GitPin::parse(entry)?,
            },
            "url" => Self::Hosted(entry["url"].as_str()?.to_owned()),
            "file" | "directory" => {
                let path = entry["path"].as_str()?;
                if !Path::new(path).is_absolute() {
                    return None;
                }
                Self::Local {
                    kind: kind.into(),
                    path: path.into(),
                }
            }
            "hostPattern" => {
                Self::HostPattern(MarketplacePattern::compile(entry["hostPattern"].as_str()?)?)
            }
            "pathPattern" => {
                Self::PathPattern(MarketplacePattern::compile(entry["pathPattern"].as_str()?)?)
            }
            "skills-dir" => Self::SkillsDirectory,
            _ => return None,
        })
    }

    fn matches(&self, source: &Value, canonical_path: Option<&str>, blocked: bool) -> bool {
        match self {
            Self::GitHub {
                repository,
                owner_wildcard,
                pin,
            } => {
                if !pin.matches(source, blocked, *owner_wildcard) {
                    return false;
                }
                let candidate = if source["source"] == "github" {
                    source["repo"].as_str().map(str::to_owned)
                } else if blocked && source["source"] == "git" {
                    let remote = source["url"].as_str().and_then(RemoteRepository::parse);
                    remote
                        .filter(|remote| remote.host == "github.com" && remote.port.is_none())
                        .map(|remote| remote.path)
                } else {
                    None
                };
                candidate.is_some_and(|candidate| {
                    if *owner_wildcard {
                        let owner = repository.strip_suffix("/*").expect("owner wildcard");
                        candidate.split_once('/').is_some_and(|(first, last)| {
                            !last.is_empty()
                                && !last.contains('/')
                                && compare(owner, first, blocked)
                        })
                    } else {
                        compare(repository, &candidate, blocked)
                    }
                })
            }
            Self::Git { url, pin } => {
                pin.matches(source, blocked, false)
                    && (source["source"] == "git" && source["url"] == *url
                        || blocked && same_repository(url, source))
            }
            Self::Hosted(url) => {
                (source["source"] == "url" && source["url"] == *url)
                    || (blocked && source["source"] == "git" && same_repository(url, source))
            }
            Self::Local { kind, path } => {
                source["source"] == *kind
                    && path_matches(source, canonical_path, blocked, |value| value == path)
            }
            Self::HostPattern(pattern) => {
                marketplace_host(source, blocked).is_some_and(|host| pattern.matches(&host))
            }
            Self::PathPattern(pattern) => path_matches(source, canonical_path, blocked, |value| {
                pattern.matches(value)
            }),
            Self::SkillsDirectory => source["source"] == "skills-dir",
        }
    }
}

fn compare(expected: &str, candidate: &str, ignore_case: bool) -> bool {
    if ignore_case {
        expected.eq_ignore_ascii_case(candidate)
    } else {
        expected == candidate
    }
}

fn local_path(source: &Value) -> Option<&str> {
    match source["source"].as_str()? {
        "file" | "directory" => source["path"]
            .as_str()
            .filter(|path| Path::new(path).is_absolute()),
        _ => None,
    }
}

pub(crate) fn canonical_local_path(source: &Value) -> Option<String> {
    Path::new(local_path(source)?)
        .canonicalize()
        .ok()?
        .into_os_string()
        .into_string()
        .ok()
}

fn path_matches(
    source: &Value,
    canonical: Option<&str>,
    blocked: bool,
    matches: impl Fn(&str) -> bool,
) -> bool {
    let original = local_path(source);
    if blocked {
        original.is_some_and(&matches) || canonical.is_some_and(matches)
    } else {
        canonical.or(original).is_some_and(matches)
    }
}

#[derive(PartialEq, Eq)]
struct RemoteRepository {
    host: String,
    port: Option<u16>,
    path: String,
}

impl RemoteRepository {
    fn parse(value: &str) -> Option<Self> {
        if value.contains("://") {
            let url = Url::parse(value).ok()?;
            return Self::new(url.host_str()?, url.port(), url.path());
        }
        let (authority, path) = value.split_once(':')?;
        let (_, host) = authority.rsplit_once('@')?;
        Self::new(host, None, path)
    }

    fn new(host: &str, port: Option<u16>, path: &str) -> Option<Self> {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let path = path.trim_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        (!host.is_empty() && !path.is_empty()).then(|| Self {
            path: if host == "github.com" {
                path.to_ascii_lowercase()
            } else {
                path.to_owned()
            },
            host,
            port,
        })
    }
}

fn same_repository(url: &str, source: &Value) -> bool {
    let Some(expected) = RemoteRepository::parse(url) else {
        return false;
    };
    let candidate = match source["source"].as_str() {
        Some("github") => source["repo"]
            .as_str()
            .and_then(|repository| RemoteRepository::new("github.com", None, repository)),
        Some("git") => source["url"].as_str().and_then(RemoteRepository::parse),
        _ => None,
    };
    candidate == Some(expected)
}

fn marketplace_host(source: &Value, blocked: bool) -> Option<String> {
    match source["source"].as_str()? {
        "github" => Some("github.com".into()),
        "url" | "git" => {
            let remote = source["url"].as_str()?;
            if remote.contains("://") {
                let url = Url::parse(remote).ok()?;
                Some(url.host_str()?.trim_end_matches('.').to_ascii_lowercase())
            } else {
                let (authority, _) = remote.split_once(':')?;
                let host = authority
                    .rsplit_once('@')
                    .map(|(_, host)| host)
                    .or_else(|| blocked.then_some(authority))?;
                (!host.is_empty()).then(|| host.trim_end_matches('.').to_ascii_lowercase())
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn policy(layer: Value) -> MarketplacePolicy {
        let mut policy = MarketplacePolicy::default();
        policy.add(layer.as_object().unwrap());
        policy
    }

    #[test]
    fn github_owner_allowlists_keep_source_spelling_case_and_exact_ref() {
        let allow = policy(json!({"strictKnownMarketplaces":[
            {"source":"github","repo":"Approved/*","ref":"v2"},
            {"source":"git","url":"ssh://git@other.example/tools/repo.git","path":"custom.json"}
        ]}));
        for source in [
            json!({"source":"github","repo":"Approved/tools","ref":"v2","path":"alternate.json"}),
            json!({"source":"git","url":"ssh://git@other.example/tools/repo.git","path":"custom.json"}),
        ] {
            assert_eq!(allow.restriction(Some(&source)), None, "{source}");
        }
        for source in [
            json!({"source":"github","repo":"approved/tools","ref":"v2"}),
            json!({"source":"github","repo":"Approved/tools"}),
            json!({"source":"git","url":"https://github.com/Approved/tools.git","ref":"v2"}),
            json!({"source":"git","url":"ssh://git@other.example/tools/repo.git"}),
        ] {
            assert_eq!(
                allow.restriction(Some(&source)),
                Some("is not in the allowed marketplace list"),
                "{source}"
            );
        }
    }

    #[test]
    fn denied_repository_aliases_and_unpinned_rules_beat_the_allowlist() {
        let restricted = policy(json!({
            "strictKnownMarketplaces":[{"source":"hostPattern","hostPattern":"example\\.com$|^github\\.com$"}],
            "blockedMarketplaces":[
                {"source":"github","repo":"Blocked/*"},
                {"source":"git","url":"git@github.com:Other/Repo.git","ref":"main"},
                {"source":"url","url":"https://gitlab.example.com/team/repo"}
            ]
        }));
        for source in [
            json!({"source":"git","url":"https://github.com/BLOCKED/tools.git/","ref":"v2","path":"alternate.json"}),
            json!({"source":"github","repo":"other/repo","ref":"main"}),
            json!({"source":"git","url":"https://gitlab.example.com/team/repo.git","ref":"main"}),
        ] {
            assert_eq!(
                restricted.restriction(Some(&source)),
                Some("is blocked by enterprise policy"),
                "{source}"
            );
        }
        assert_eq!(
            restricted.restriction(Some(
                &json!({"source":"github","repo":"other/repo","ref":"test"})
            )),
            None
        );
    }

    #[test]
    fn pattern_rules_treat_local_paths_and_network_hosts_as_distinct() {
        let restricted = policy(json!({"strictKnownMarketplaces":[
            {"source":"pathPattern","pathPattern":"approved/?$"},
            {"source":"hostPattern","hostPattern":"^git\\.example\\.com$"},
            {"source":"hostPattern","hostPattern":"["},
            {"source":"url","url":"https://cdn.example/catalog.json"}
        ]}));
        for source in [
            json!({"source":"directory","path":"/opt/approved"}),
            json!({"source":"git","url":"git@git.example.com:org/repo.git"}),
            json!({"source":"url","url":"https://cdn.example/catalog.json","headers":{"X-Fixture":"fixture"}}),
        ] {
            assert_eq!(restricted.restriction(Some(&source)), None, "{source}");
        }
        for source in [
            json!({"source":"directory","path":"/opt/git.example.com"}),
            json!({"source":"url","url":"https://rogue.example/approved"}),
            json!({"source":"url","url":"https://cdn.example/catalog.json/"}),
        ] {
            assert!(restricted.restriction(Some(&source)).is_some(), "{source}");
        }
    }

    #[test]
    fn local_allowlists_use_the_resolved_path_of_a_registered_source() {
        let fixture = noa_code_tools::tempdir().unwrap();
        let allowed = fixture.path().join("allowed");
        let outside = fixture.path().join("outside");
        std::fs::create_dir(&allowed).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let linked = allowed.join("redirect");
        std::os::unix::fs::symlink(&outside, &linked).unwrap();
        let policy = policy(json!({
            "strictKnownMarketplaces":[{"source":"pathPattern","pathPattern":"/allowed(?:/|$)"}]
        }));
        assert_eq!(
            policy.restriction(Some(&json!({"source":"directory","path":allowed}))),
            None
        );
        assert_eq!(
            policy.restriction(Some(&json!({"source":"directory","path":linked}))),
            Some("is not in the allowed marketplace list")
        );
    }
}
