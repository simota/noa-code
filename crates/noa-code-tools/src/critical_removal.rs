use std::fmt;
use std::path::{Path, PathBuf};

use crate::hooks::shell_calls;
use crate::permissions::{canonical_or_requested, normalize};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RemovalWarning {
    CriticalPath(PathBuf),
    MountedPath(PathBuf),
    Unresolved,
}

impl fmt::Display for RemovalWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CriticalPath(path) => write!(f, "Removal targets a critical path {path:?}"),
            Self::MountedPath(path) => write!(f, "Removal targets a mounted drive path {path:?}"),
            Self::Unresolved => {
                f.write_str("The removal target could not be determined before execution")
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct RemovalOptions {
    pub(crate) disable_inline_shell_prompt: bool,
    pub(crate) strict_inline_shell_prompt: bool,
    pub(crate) disable_mounted_drive_prompt: bool,
    pub(crate) disable_substitution_prompt: bool,
}

impl RemovalOptions {
    pub(crate) fn from_env() -> Self {
        let enabled = |name| std::env::var_os(name).is_some_and(|value| value == "1");
        let disable_inline_shell_prompt = enabled("CLAUDE_CODE_DISABLE_INLINE_SHELL_RM_PROMPT");
        Self {
            disable_inline_shell_prompt,
            strict_inline_shell_prompt: !disable_inline_shell_prompt
                && enabled("CLAUDE_CODE_STRICT_INLINE_SHELL_RM_PROMPT"),
            disable_mounted_drive_prompt: enabled("CLAUDE_CODE_DISABLE_MOUNTED_DRIVE_RM_PROMPT"),
            disable_substitution_prompt: enabled("CLAUDE_CODE_DISABLE_SUBSTITUTION_RM_PROMPT"),
        }
    }
}

pub(crate) fn disable_dangerous_rm_timeout() -> bool {
    std::env::var_os("CLAUDE_CODE_DISABLE_DANGEROUS_RM_TIMEOUT").is_some_and(|value| value == "1")
}

pub(crate) fn check(
    command: &str,
    workspace: &Path,
    working: &Path,
    additional: &[PathBuf],
) -> Option<RemovalWarning> {
    check_with_options(
        command,
        workspace,
        working,
        additional,
        RemovalOptions::from_env(),
    )
}

pub(crate) fn check_with_options(
    command: &str,
    workspace: &Path,
    working: &Path,
    additional: &[PathBuf],
    options: RemovalOptions,
) -> Option<RemovalWarning> {
    RemovalScope {
        workspace,
        working,
        home: std::env::home_dir().as_deref(),
        additional,
        options,
        inline_var_only: false,
        inline_strict: false,
    }
    .script(command, 0)
}

struct RemovalScope<'a> {
    workspace: &'a Path,
    working: &'a Path,
    home: Option<&'a Path>,
    additional: &'a [PathBuf],
    options: RemovalOptions,
    inline_var_only: bool,
    inline_strict: bool,
}

impl RemovalScope<'_> {
    fn script(&self, command: &str, depth: u8) -> Option<RemovalWarning> {
        if depth >= 8 {
            return (self.inline_strict || mentions_removal(command))
                .then_some(RemovalWarning::Unresolved);
        }
        let (calls, complete) = shell_calls(command);
        let mut cwd = self.working.to_owned();
        for call in calls {
            if let Some((program, args)) = call.split_first()
                && executable(program) == "cd"
            {
                if let Some(path) = args.first().and_then(|arg| self.resolve(&cwd, arg)) {
                    cwd = path;
                } else if args.is_empty()
                    && let Some(home) = self.home
                {
                    cwd = home.to_owned();
                }
            } else if self.inline_strict
                && let Some((program, _)) = call.split_first()
                && (program.contains(['$', '`']) || executable(program) == "eval")
            {
                return Some(RemovalWarning::Unresolved);
            } else if let Some(warning) = self.call(&cwd, &call, depth).or_else(|| {
                (cwd != self.working)
                    .then(|| self.call(self.working, &call, depth))
                    .flatten()
            }) {
                return Some(warning);
            }
        }
        (!complete && (self.inline_strict || mentions_removal(command)))
            .then_some(RemovalWarning::Unresolved)
    }

    fn call(&self, cwd: &Path, call: &[String], depth: u8) -> Option<RemovalWarning> {
        let (program, args) = call.split_first()?;
        if depth >= 8 {
            return (self.inline_strict || call.iter().any(|word| mentions_removal(word)))
                .then_some(RemovalWarning::Unresolved);
        }
        match executable(program) {
            name @ ("rm" | "rmdir") => {
                let switches = args
                    .iter()
                    .take_while(|arg| *arg != "--")
                    .filter(|arg| arg.starts_with('-'));
                let recursive = switches.clone().any(|arg| {
                    arg == "--recursive" || !arg.starts_with("--") && arg.contains(['R', 'r'])
                });
                let parents = name == "rmdir"
                    && switches.clone().any(|arg| {
                        arg == "--parents" || !arg.starts_with("--") && arg.contains('p')
                    });
                let mut options = true;
                for arg in args {
                    if options && arg == "--" {
                        options = false;
                    } else if !options || !arg.starts_with('-') || arg == "-" {
                        if let Some(warning) = self.target(cwd, arg, recursive) {
                            return Some(warning);
                        }
                        if parents
                            && !self.inline_var_only
                            && let Some(warning) = Path::new(arg)
                                .ancestors()
                                .skip(1)
                                .filter_map(Path::to_str)
                                .find_map(|parent| self.target(cwd, parent, false))
                        {
                            return Some(warning);
                        }
                    }
                }
                None
            }
            "bash" | "sh" | "dash" | "zsh" | "ksh" => {
                let option = args
                    .iter()
                    .take_while(|arg| arg.starts_with('-') && *arg != "--")
                    .position(|arg| !arg.starts_with("--") && arg.contains('c'))?;
                let Some(script) = args.get(option + 1) else {
                    return self
                        .options
                        .strict_inline_shell_prompt
                        .then_some(RemovalWarning::Unresolved);
                };
                if self.options.disable_inline_shell_prompt {
                    return RemovalScope {
                        working: cwd,
                        inline_var_only: true,
                        inline_strict: false,
                        ..*self
                    }
                    .script(script, depth + 1);
                }
                RemovalScope {
                    working: cwd,
                    inline_strict: self.inline_strict || self.options.strict_inline_shell_prompt,
                    ..*self
                }
                .script(script, depth + 1)
            }
            "find" => {
                let exec = args.iter().position(|arg| {
                    matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
                })?;
                self.call(cwd, &args[exec + 1..], depth + 1)
            }
            _ => None,
        }
    }

    fn resolve(&self, cwd: &Path, target: &str) -> Option<PathBuf> {
        for (prefix, base) in [("~", self.home), ("$HOME", self.home), ("$PWD", Some(cwd))] {
            if target == prefix {
                return base.map(Path::to_owned);
            }
            if let Some(rest) = target
                .strip_prefix(prefix)
                .and_then(|tail| tail.strip_prefix('/'))
            {
                return base
                    .filter(|_| !rest.contains(['$', '`']))
                    .map(|base| base.join(rest.trim_start_matches('/')));
            }
        }
        (!target.contains(['$', '`']) && !target.starts_with('~')).then(|| cwd.join(target))
    }

    fn target(&self, cwd: &Path, target: &str, recursive: bool) -> Option<RemovalWarning> {
        if target.is_empty() {
            return None;
        }
        if target.bytes().all(|byte| byte == b'\\') {
            return (!self.inline_var_only).then_some(RemovalWarning::Unresolved);
        }
        let target = target.trim_end_matches('/');
        let (base, glob) = match target.strip_suffix("/*") {
            Some(base) => (base, true),
            None if target == "*" => (".", true),
            None => (target, false),
        };
        let base = if base.is_empty() { "/" } else { base };
        if base.contains(['$', '`']) && self.resolve(cwd, base).is_none() {
            if self.options.disable_substitution_prompt
                && recursive
                && !glob
                && is_pure_command_substitution(target)
            {
                return None;
            }
            return Some(RemovalWarning::Unresolved);
        }
        if glob && base.contains(['*', '?', '[']) {
            return (!self.inline_var_only).then_some(RemovalWarning::Unresolved);
        }
        if self.inline_var_only {
            return None;
        }
        let path = self.resolve(cwd, base)?;
        let path_warning = |resolved: PathBuf| {
            if resolved.components().count() <= 2
                || self.workspace.starts_with(&resolved)
                || self.working.starts_with(&resolved)
                || cwd.starts_with(&resolved)
                || self.home == Some(resolved.as_path())
                || glob && self.additional.iter().any(|dir| dir.starts_with(&resolved))
            {
                return Some(RemovalWarning::CriticalPath(resolved));
            }
            (!self.options.disable_mounted_drive_prompt
                && (recursive || glob)
                && mounted_path(&resolved))
            .then_some(RemovalWarning::MountedPath(resolved))
        };
        path_warning(normalize(&path))
            .or_else(|| path_warning(normalize(&canonical_or_requested(&path))))
    }
}

fn is_pure_command_substitution(target: &str) -> bool {
    if let Some(inner) = target.strip_prefix("$(")
        && target.ends_with(')')
    {
        let mut depth = 1usize;
        let mut quote = None;
        let mut escaped = false;
        for (index, ch) in inner.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            match (quote, ch) {
                (Some('\''), '\'') => quote = None,
                (Some('\''), _) => {}
                (Some('"'), '\\') => escaped = true,
                (Some('"'), '"') => quote = None,
                (Some('"'), _) => {}
                (None, '\\') => escaped = true,
                (None, '\'' | '"') => quote = Some(ch),
                (None, '(') => depth += 1,
                (None, ')') => {
                    depth -= 1;
                    if depth == 0 {
                        return index + ch.len_utf8() == inner.len();
                    }
                }
                _ => {}
            }
        }
        return false;
    }
    if let Some(inner) = target
        .strip_prefix('`')
        .and_then(|rest| rest.strip_suffix('`'))
    {
        let mut escaped = false;
        for ch in inner.chars() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '`' {
                return false;
            }
        }
        return !inner.is_empty();
    }
    false
}

fn executable(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn mentions_removal(command: &str) -> bool {
    command
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|word| matches!(word, "rm" | "rmdir"))
}

fn mounted_path(path: &Path) -> bool {
    [
        ("/Volumes", 2),
        ("/System/Volumes", 2),
        ("/media", 3),
        ("/run/media", 3),
    ]
    .into_iter()
    .any(|(root, max)| {
        path.strip_prefix(root)
            .is_ok_and(|relative| relative.components().count() <= max)
    }) || path.strip_prefix("/mnt").is_ok_and(|relative| {
        let mut parts = relative.iter();
        let first = parts.next();
        let second = parts.next();
        first.is_some()
            && (second.is_none()
                || parts.next().is_none()
                    && first.and_then(|name| name.to_str()).is_some_and(|name| {
                        name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic()
                    }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critical_removal_checks_direct_nested_and_indirect_targets_without_running_them() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let home = root.path().join("home");
        let extra = root.path().join("extra");
        let scope = RemovalScope {
            workspace: &workspace,
            working: &workspace,
            home: Some(&home),
            additional: std::slice::from_ref(&extra),
            options: RemovalOptions::default(),
            inline_var_only: false,
            inline_strict: false,
        };
        for (command, expected) in [
            (
                "rm -rf /".to_owned(),
                Some(RemovalWarning::CriticalPath("/".into())),
            ),
            (
                "rmdir .".to_owned(),
                Some(RemovalWarning::CriticalPath(workspace.clone())),
            ),
            (
                "timeout 1 rmdir ../workspace".to_owned(),
                Some(RemovalWarning::CriticalPath(workspace.clone())),
            ),
            (
                "sh -c 'rm -rf ~'".to_owned(),
                Some(RemovalWarning::CriticalPath(home.clone())),
            ),
            (
                "echo \"$(rmdir ~)\"".to_owned(),
                Some(RemovalWarning::CriticalPath(home.clone())),
            ),
            (
                "cd build && rmdir ..".to_owned(),
                Some(RemovalWarning::CriticalPath(workspace.clone())),
            ),
            (
                "rmdir -p ./build/empty".to_owned(),
                Some(RemovalWarning::CriticalPath(workspace.clone())),
            ),
            (
                "rm -rf \"$TARGET\"/*".to_owned(),
                Some(RemovalWarning::Unresolved),
            ),
            (
                "rm /mnt/d/build -r".to_owned(),
                Some(RemovalWarning::MountedPath("/mnt/d/build".into())),
            ),
            (
                format!("rm -rf {}/*", extra.display()),
                Some(RemovalWarning::CriticalPath(extra.clone())),
            ),
            ("echo 'rm -rf /'".to_owned(), None),
            (format!("rmdir {}", extra.display()), None),
            ("rm -r build/cache".to_owned(), None),
        ] {
            assert_eq!(scope.script(&command, 0), expected, "{command}");
        }
    }

    #[test]
    fn critical_removal_env_options_control_mounted_substitution_and_inline_checks() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let home = root.path().join("home");
        let scope = |options| RemovalScope {
            workspace: &workspace,
            working: &workspace,
            home: Some(&home),
            additional: &[],
            options,
            inline_var_only: false,
            inline_strict: false,
        };

        let no_mounted = scope(RemovalOptions {
            disable_mounted_drive_prompt: true,
            ..RemovalOptions::default()
        });
        assert_eq!(no_mounted.script("rm -rf /Volumes/USB/build", 0), None);
        assert_eq!(no_mounted.script("rm -r /mnt/d/build", 0), None);
        assert_eq!(
            no_mounted.script("rm -rf /mnt", 0),
            Some(RemovalWarning::CriticalPath("/mnt".into()))
        );

        let no_sub = scope(RemovalOptions {
            disable_substitution_prompt: true,
            ..RemovalOptions::default()
        });
        assert_eq!(no_sub.script("rm -rf \"$(cat target.txt)\"", 0), None);
        assert_eq!(no_sub.script("rm -rf \"`cat target.txt`\"", 0), None);
        assert_eq!(
            no_sub.script("rm -rf \"$(cat target.txt)\"/*", 0),
            Some(RemovalWarning::Unresolved)
        );
        assert_eq!(
            no_sub.script("rm -rf ~/\"$(cat target.txt)\"", 0),
            Some(RemovalWarning::Unresolved)
        );

        let no_inline = scope(RemovalOptions {
            disable_inline_shell_prompt: true,
            strict_inline_shell_prompt: false,
            ..RemovalOptions::default()
        });
        assert_eq!(no_inline.script("bash -c 'rm -rf ~'", 0), None);
        assert_eq!(
            no_inline.script("sh -c 'rm -rf \"$1\"/*'", 0),
            Some(RemovalWarning::Unresolved)
        );
        assert_eq!(
            no_inline.script("rm -rf ~", 0),
            Some(RemovalWarning::CriticalPath(home.clone()))
        );

        let strict_inline = scope(RemovalOptions {
            strict_inline_shell_prompt: true,
            ..RemovalOptions::default()
        });
        assert_eq!(strict_inline.script("bash -c 'echo hello'", 0), None);
        assert_eq!(
            strict_inline.script("bash -c \"$DYNAMIC_CMD\"", 0),
            Some(RemovalWarning::Unresolved)
        );
        assert_eq!(
            strict_inline.script("sh -c 'eval \"$PAYLOAD\"'", 0),
            Some(RemovalWarning::Unresolved)
        );
        assert_eq!(
            strict_inline.script("bash -c 'echo \"unterminated'", 0),
            Some(RemovalWarning::Unresolved)
        );
        assert_eq!(
            scope(RemovalOptions::default()).script("bash -c \"$DYNAMIC_CMD\"", 0),
            None
        );
    }
}
