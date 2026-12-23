use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use super::{Access, WorktreePaths, normalize, whole_tool};

#[derive(Clone, Default)]
pub(super) struct FileRules {
    pub(super) whole: Access,
    pub(super) allow_whole: bool,
    pub(super) paths: Vec<PathRule>,
}

#[derive(Clone)]
pub(super) struct PathRule {
    pub(super) anchor: PathBuf,
    pub(super) pattern: String,
    matcher: Gitignore,
    pub(super) access: Access,
    pub(super) sandbox: bool,
}

impl FileRules {
    pub(super) fn permits_cd(&self, path: &Path) -> bool {
        let mut allowed = self
            .paths
            .iter()
            .filter(|rule| rule.access == Access::Allow)
            .peekable();
        self.allow_whole || allowed.peek().is_none() || allowed.any(|rule| rule.matches_cd(path))
    }

    pub(super) fn add_cd_permission(
        &mut self,
        cwd: &Path,
        source: &Path,
        pattern: Option<&str>,
        access: Access,
    ) -> Result<(), &'static str> {
        let Some(pattern) = pattern else {
            if access == Access::Allow {
                self.allow_whole = true;
            } else {
                self.whole = self.whole.max(access);
            }
            return Ok(());
        };
        if pattern.is_empty() || pattern.starts_with('!') {
            return Err("invalid Cd permission pattern");
        }
        let (anchor, pattern) = if let Some(pattern) = pattern.strip_prefix("//") {
            (PathBuf::from("/"), pattern)
        } else if let Some(pattern) = pattern.strip_prefix("~/") {
            (home()?, pattern)
        } else if let Some(pattern) = pattern.strip_prefix('/') {
            (source.to_owned(), pattern)
        } else {
            (
                cwd.to_owned(),
                pattern.strip_prefix("./").unwrap_or(pattern),
            )
        };
        let pattern = pattern.trim_end_matches('/');
        let pattern = if matches!(pattern, "" | ".") {
            ".".to_owned()
        } else {
            format!("/{pattern}")
        };
        self.paths.push(PathRule {
            matcher: build_matcher(&anchor, &pattern)?,
            anchor,
            pattern,
            access,
            sandbox: false,
        });
        Ok(())
    }

    fn matches(
        rule: &PathRule,
        path: &Path,
        directory: bool,
        worktree: Option<&WorktreePaths>,
    ) -> bool {
        rule.matches(path, directory)
            || worktree
                .and_then(|paths| paths.in_origin(path))
                .is_some_and(|origin| rule.matches(&origin, directory))
    }

    pub(super) fn restricted(&self) -> bool {
        self.restricted_except_sandbox(false)
    }

    pub(super) fn restricted_except_sandbox(&self, sandbox_attached: bool) -> bool {
        self.whole != Access::Allow
            || self
                .paths
                .iter()
                .any(|rule| rule.access != Access::Allow && !(rule.sandbox && sandbox_attached))
    }

    pub(super) fn explicitly_allows(
        &self,
        requested: &Path,
        actual: &Path,
        directory: bool,
        worktree: Option<&WorktreePaths>,
    ) -> bool {
        let requested = normalize(requested);
        self.allow_whole
            || self
                .paths
                .iter()
                .filter(|rule| rule.access == Access::Allow)
                .any(|rule| {
                    Self::matches(rule, &requested, directory, worktree)
                        && Self::matches(rule, actual, directory, worktree)
                })
    }

    pub(super) fn access(
        &self,
        requested: &Path,
        actual: &Path,
        directory: bool,
        worktree: Option<&WorktreePaths>,
    ) -> Access {
        if self.paths.is_empty() {
            return self.whole;
        }
        let normalized = normalize(requested);
        self.paths
            .iter()
            .filter(|rule| {
                [requested, normalized.as_path(), actual]
                    .iter()
                    .any(|path| Self::matches(rule, path, directory, worktree))
            })
            .map(|rule| rule.access)
            .max()
            .unwrap_or_default()
            .max(self.whole)
    }

    pub(super) fn add_permission(
        &mut self,
        cwd: &Path,
        source: &Path,
        pattern: Option<&str>,
        access: Access,
    ) -> Result<(), &'static str> {
        if access == Access::Allow && whole_tool(pattern) {
            if pattern.is_none() {
                self.allow_whole = true;
                return Ok(());
            }
            return self.add_pattern(cwd, "**", true, access);
        }
        let Some(pattern) = pattern.filter(|pattern| !whole_tool(Some(pattern))) else {
            self.whole = self.whole.max(access);
            return Ok(());
        };
        if pattern.starts_with('!') {
            return Ok(());
        }
        if let Some(pattern) = pattern.strip_prefix("//") {
            self.add_pattern(Path::new("/"), pattern, true, access)
        } else if let Some(pattern) = pattern.strip_prefix("~/") {
            self.add_pattern(&home()?, pattern, true, access)
        } else if let Some(pattern) = pattern.strip_prefix('/') {
            self.add_pattern(source, pattern, true, access)
        } else if let Some(pattern) = pattern.strip_prefix("./") {
            self.add_pattern(cwd, pattern, true, access)
        } else {
            let anchored = access == Access::Allow
                && pattern
                    .strip_suffix("/**")
                    .is_some_and(|directory| !directory.contains('/'));
            self.add_pattern(cwd, pattern, anchored, access)
        }
    }

    pub(super) fn add_sandbox(&mut self, source: &Path, pattern: &str) -> Result<(), &'static str> {
        let (anchor, pattern) = if pattern == "~" {
            (home()?, "")
        } else if let Some(pattern) = pattern.strip_prefix('/') {
            (Path::new("/").to_owned(), pattern)
        } else if let Some(pattern) = pattern.strip_prefix("~/") {
            (home()?, pattern)
        } else {
            (
                source.to_owned(),
                pattern.strip_prefix("./").unwrap_or(pattern),
            )
        };
        self.add_pattern(&anchor, pattern, true, Access::Deny)
    }

    fn add_pattern(
        &mut self,
        anchor: &Path,
        pattern: &str,
        anchored: bool,
        access: Access,
    ) -> Result<(), &'static str> {
        let anchor = anchor.canonicalize().unwrap_or_else(|_| normalize(anchor));
        let pattern = pattern.trim_end_matches('/');
        if matches!(pattern, "" | "." | "**") {
            self.paths.push(PathRule {
                matcher: build_matcher(&anchor, "**")?,
                pattern: "**".into(),
                anchor,
                access,
                sandbox: false,
            });
            return Ok(());
        }
        let original = if anchored {
            format!("/{pattern}")
        } else {
            pattern.to_owned()
        };
        self.paths.push(PathRule {
            matcher: build_matcher(&anchor, &original)?,
            pattern: original,
            anchor: anchor.clone(),
            access,
            sandbox: false,
        });
        let literal = pattern
            .split('/')
            .take_while(|part| !part.contains(['*', '?', '[', '\\']))
            .collect::<Vec<_>>();
        if access != Access::Allow
            && (anchored || pattern.contains('/') && !pattern.starts_with("**/"))
            && !literal.is_empty()
        {
            let requested = anchor.join(literal.join("/"));
            if let Ok(resolved) = requested.canonicalize()
                && resolved != requested
            {
                let suffix = pattern
                    .split('/')
                    .skip(literal.len())
                    .collect::<Vec<_>>()
                    .join("/");
                let path = resolved.join(suffix);
                let pattern = path
                    .to_str()
                    .ok_or("permission rule resolves to a non-UTF-8 path")?;
                self.paths.push(PathRule {
                    anchor: "/".into(),
                    matcher: build_matcher(Path::new("/"), pattern)?,
                    pattern: pattern.into(),
                    access,
                    sandbox: false,
                });
            }
        }
        Ok(())
    }
}

impl PathRule {
    pub(super) fn matches_cd(&self, path: &Path) -> bool {
        path.starts_with(&self.anchor)
            && (self.pattern == "." && path == self.anchor
                || self.matcher.matched(path, true).is_ignore())
    }

    pub(super) fn seatbelt_regex(&self) -> Option<String> {
        let anchor = self.anchor.to_str()?.trim_end_matches('/');
        let (body, anywhere) = match self.pattern.strip_prefix('/') {
            Some(body) => (body, false),
            None => (self.pattern.as_str(), !self.pattern.contains('/')),
        };
        let mut regex = format!("^{}/", regex::escape(anchor));
        if anywhere {
            regex.push_str("(.*/)?");
        }
        let segments = body.split('/').collect::<Vec<_>>();
        for (index, segment) in segments.iter().enumerate() {
            let last = index + 1 == segments.len();
            if *segment == "**" {
                if !last {
                    regex.push_str("(.*/)?");
                } else if regex.ends_with('/') && index > 0 {
                    regex.pop();
                    regex.push_str("(/.*)?");
                } else {
                    regex.push_str(".*");
                }
                continue;
            }
            glob_segment_regex(segment, &mut regex)?;
            if !last {
                regex.push('/');
            }
        }
        regex.push_str("(/.*)?$");
        (!regex.contains('"')).then_some(regex)
    }

    fn matches(&self, path: &Path, directory: bool) -> bool {
        path.starts_with(&self.anchor)
            && self
                .matcher
                .matched_path_or_any_parents(path, directory)
                .is_ignore()
    }
}

fn build_matcher(anchor: &Path, pattern: &str) -> Result<Gitignore, &'static str> {
    let mut builder = GitignoreBuilder::new(anchor);
    if let Some(prefix) = pattern.strip_suffix("/**") {
        builder
            .add_line(None, prefix)
            .map_err(|_| "invalid path permission pattern")?;
    }
    builder
        .add_line(None, pattern)
        .map_err(|_| "invalid path permission pattern")?;
    builder
        .build()
        .map_err(|_| "invalid path permission pattern")
}

fn glob_segment_regex(segment: &str, regex: &mut String) -> Option<()> {
    let mut characters = segment.chars();
    while let Some(character) = characters.next() {
        match character {
            '*' => regex.push_str("[^/]*"),
            '?' => regex.push_str("[^/]"),
            '[' => {
                let class = characters.as_str();
                let end = class.char_indices().skip(1).find(|&(_, c)| c == ']')?.0;
                let (members, negated) = match class[..end].strip_prefix(['!', '^']) {
                    Some(members) => (members, true),
                    None => (&class[..end], false),
                };
                if members.is_empty() || members.contains(['\\', '[']) {
                    return None;
                }
                regex.push('[');
                if negated {
                    regex.push('^');
                }
                regex.push_str(members);
                regex.push(']');
                characters = class[end + 1..].chars();
            }
            '\\' => regex.push_str(&regex::escape(&characters.next()?.to_string())),
            other => regex.push_str(&regex::escape(&other.to_string())),
        }
    }
    Some(())
}

fn home() -> Result<PathBuf, &'static str> {
    std::env::home_dir().ok_or("home directory is unavailable for a path permission rule")
}
