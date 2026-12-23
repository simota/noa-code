use std::path::Path;

use super::Access;
use crate::hooks::{RestrictedShell, command_text_matches, literal_command};

pub(super) fn read_only(command: &str) -> bool {
    simple_commands(command)
        .is_some_and(|parts| !parts.is_empty() && parts.into_iter().all(read_only_command))
}

pub(super) fn preapprovable_read(command: &str) -> bool {
    if command.is_empty()
        || command.len() > 512
        || command.chars().any(|ch| ch.is_control() || ch == '*')
    {
        return false;
    }
    literal_command(command).is_some_and(|words| match executable_name(&words) {
        "echo" => false,
        "rg" => {
            words.get(1).is_some_and(|arg| arg == "--no-config")
                && crate::bash_read::file_operand(&words).is_some()
        }
        _ => read_only_words(&words),
    })
}

pub(super) fn allows_skill_grant(cwd: &Path, command: &str) -> bool {
    let bare = cwd.ancestors().find_map(|directory| {
        if directory.join(".git").exists() {
            return Some(false);
        }
        (directory.join("HEAD").is_file()
            && (directory.join("refs").is_dir() || directory.join("commondir").is_file()))
        .then_some(true)
    }) == Some(true);
    !bare
        || simple_commands(command).is_some_and(|commands| {
            commands.into_iter().all(|part| {
                literal_command(part).is_some_and(|words| {
                    !words
                        .iter()
                        .any(|word| word.rsplit('/').next() == Some("git"))
                })
            })
        })
}

pub(crate) fn skill_exit_one_is_success(command: &str) -> bool {
    let Some(last) = simple_commands(command).and_then(|parts| parts.last().copied()) else {
        return false;
    };
    last.split_ascii_whitespace().next() == Some("[")
        || literal_command(last).is_some_and(|words| match words[0].rsplit('/').next().unwrap() {
            "grep" | "rg" | "egrep" | "fgrep" | "find" | "diff" | "test" | "[" => true,
            "git" => words
                .get(1)
                .is_some_and(|arg| matches!(arg.as_str(), "diff" | "grep")),
            _ => false,
        })
}

fn read_only_command(command: &str) -> bool {
    literal_command(command).is_some_and(|words| read_only_words(&words))
}

fn executable_name(words: &[String]) -> &str {
    let executable = words[0].as_str();
    executable
        .strip_prefix("/usr/bin/")
        .or_else(|| executable.strip_prefix("/bin/"))
        .unwrap_or(executable)
}

fn read_only_words(words: &[String]) -> bool {
    match executable_name(words) {
        "ls" | "cat" | "echo" | "pwd" | "head" | "tail" | "wc" | "diff" | "stat" | "du" => true,
        "which" => words[1..]
            .iter()
            .all(|arg| !arg.starts_with('-') || arg == "-a"),
        "find" => !words[1..].iter().any(|arg| {
            matches!(
                arg.as_str(),
                "-delete"
                    | "-exec"
                    | "-execdir"
                    | "-ok"
                    | "-okdir"
                    | "-fls"
                    | "-fprint"
                    | "-fprint0"
                    | "-fprintf"
            )
        }),
        "sed" | "nl" | "grep" | "egrep" | "fgrep" => {
            crate::bash_read::file_operand(words).is_some()
        }
        _ => false,
    }
}

pub(super) fn restriction<'a>(
    command: &str,
    rules: impl Iterator<Item = (&'a String, &'a Access)>,
) -> Access {
    let mut rules = rules
        .filter(|(_, access)| **access != Access::Allow)
        .peekable();
    if rules.peek().is_none() {
        return Access::Allow;
    }
    let shell = RestrictedShell::new(command);
    let simple = simple_commands(command);
    rules
        .filter(|(pattern, _)| {
            shell.matches(pattern)
                || simple.as_ref().is_some_and(|commands| {
                    commands
                        .iter()
                        .any(|part| command_text_matches(pattern, part))
                })
        })
        .map(|(_, access)| *access)
        .max()
        .unwrap_or_default()
}

pub(super) fn allowed<'a>(command: &str, rules: impl Iterator<Item = &'a str> + Clone) -> bool {
    if rules.clone().next().is_none() {
        return false;
    }
    if rules.clone().any(|pattern| exact_match(pattern, command)) {
        return true;
    }
    simple_commands(command).is_some_and(|commands| {
        !commands.is_empty()
            && commands.iter().all(|part| {
                rules.clone().any(|pattern| {
                    exact_match(pattern, part)
                        || wildcard_eligible(part) && command_text_matches(pattern, part)
                })
            })
    })
}

fn exact_match(pattern: &str, command: &str) -> bool {
    !pattern.contains('*') && pattern == command
}

pub(super) fn ignored_auto_allow(pattern: &str) -> bool {
    if !pattern.contains('*') {
        return false;
    }
    let mut words = pattern
        .strip_suffix(":*")
        .unwrap_or(pattern)
        .split_ascii_whitespace();
    let Some(executable) = words.next().filter(|word| wildcard_eligible(word)) else {
        return true;
    };
    let name = executable.rsplit('/').next().expect("shell executable");
    let versioned_interpreter = [
        "python", "pypy", "ruby", "perl", "php", "lua", "node", "nodejs",
    ]
    .into_iter()
    .any(|prefix| {
        name.strip_prefix(prefix).is_some_and(|version| {
            version
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
        })
    });
    if versioned_interpreter
        || matches!(
            name,
            "sh" | "bash"
                | "dash"
                | "zsh"
                | "fish"
                | "ksh"
                | "ash"
                | "csh"
                | "tcsh"
                | "pwsh"
                | "powershell"
                | "deno"
                | "tsx"
                | "ts-node"
                | "ipython"
                | "luajit"
                | "julia"
                | "java"
                | "jshell"
                | "groovy"
                | "tclsh"
                | "awk"
                | "gawk"
                | "mawk"
                | "sed"
                | "env"
                | "busybox"
                | "toybox"
                | "sudo"
                | "doas"
                | "su"
                | "runuser"
                | "chroot"
                | "unshare"
                | "systemd-run"
                | "npx"
                | "bunx"
                | "uvx"
                | "make"
                | "gmake"
                | "just"
                | "set"
                | "export"
                | "declare"
                | "typeset"
                | "rm"
                | "rmdir"
        )
    {
        return true;
    }
    let execution_actions: &[&str] = match name {
        "git" => &["config", "rebase", "filter-branch", "submodule"],
        "npm" | "pnpm" | "yarn" | "bun" => &[
            "run",
            "run-script",
            "exec",
            "x",
            "dlx",
            "create",
            "install",
            "add",
        ],
        "cargo" => &["run", "rustc", "install"],
        "go" => &["run", "tool"],
        "uv" => &["run", "tool"],
        "pip" | "pip3" | "pipx" => &["run", "install"],
        "docker" | "podman" => &["run", "exec", "build", "compose"],
        "kubectl" => &["run", "exec", "debug"],
        _ => return false,
    };
    words.next().is_none_or(|action| {
        !action.starts_with(|ch: char| ch.is_ascii_alphanumeric())
            || !action
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
            || execution_actions.contains(&action)
    })
}

pub(super) fn destructive_allow(input: &str) -> bool {
    simple_commands(input).is_some_and(|commands| {
        commands.into_iter().any(|command| {
            let mut args = command.split_ascii_whitespace();
            let Some(program) = args.next().and_then(|word| word.rsplit('/').next()) else {
                return false;
            };
            match program {
                "rm" | "rmdir" | "shred" | "truncate" => args.next().is_some(),
                "git" => match args.next() {
                    Some("reset") => args.any(|arg| arg == "--hard"),
                    Some("clean") => args.any(|arg| {
                        arg == "--force"
                            || arg
                                .strip_prefix('-')
                                .is_some_and(|flags| !flags.starts_with('-') && flags.contains('f'))
                    }),
                    Some("push") => args.any(|arg| {
                        matches!(arg, "--force" | "--force-with-lease" | "-f")
                            || arg.starts_with("--force-with-lease=")
                    }),
                    Some("branch") => args.any(|arg| arg == "-D"),
                    _ => false,
                },
                _ => false,
            }
        })
    })
}

fn wildcard_eligible(command: &str) -> bool {
    let executable = command.split([' ', '\t']).next().unwrap();
    if executable.is_empty()
        || !executable
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./+-".contains(&byte))
    {
        return false;
    }
    !matches!(
        executable.rsplit('/').next().unwrap(),
        "." | "builtin"
            | "command"
            | "eval"
            | "exec"
            | "find"
            | "flock"
            | "ionice"
            | "nice"
            | "nohup"
            | "setsid"
            | "source"
            | "stdbuf"
            | "tee"
            | "time"
            | "timeout"
            | "trap"
            | "watch"
            | "xargs"
    )
}

fn simple_commands(command: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut chars = command.char_indices().peekable();
    let mut quote = None;
    let mut start = 0;
    let mut needs_command = false;
    while let Some((index, ch)) = chars.next() {
        if quote == Some(ch) {
            quote = None;
        } else if quote == Some('\'') {
            continue;
        } else if ch == '\\' {
            if chars.next()?.1 == '\n' {
                return None;
            }
        } else if matches!(ch, '$' | '`' | '\0') {
            return None;
        } else if quote.is_none() {
            match ch {
                '\'' | '"' => quote = Some(ch),
                '<' | '>' | '(' | ')' | '{' | '}' | '#' | '\r' => return None,
                ';' | '&' | '|' | '\n' => {
                    let part = command[start..index].trim_matches([' ', '\t']);
                    if !part.is_empty() {
                        parts.push(part);
                        needs_command = false;
                    } else if ch != '\n' {
                        return None;
                    }
                    start = index + 1;
                    if ch == '|' {
                        needs_command = true;
                        if chars
                            .next_if(|(_, next)| matches!(next, '|' | '&'))
                            .is_some()
                        {
                            start += 1;
                        }
                    } else if ch == '&' && chars.next_if(|(_, next)| *next == '&').is_some() {
                        needs_command = true;
                        start += 1;
                    }
                }
                _ => {}
            }
        }
    }
    let last = command[start..].trim_matches([' ', '\t']);
    if quote.is_some() || needs_command && last.is_empty() {
        return None;
    }
    if !last.is_empty() {
        parts.push(last);
    }
    if parts.iter().any(|part| {
        matches!(
            part.split([' ', '\t']).next().unwrap(),
            "if" | "then"
                | "elif"
                | "else"
                | "fi"
                | "while"
                | "until"
                | "for"
                | "select"
                | "do"
                | "done"
                | "case"
                | "esac"
                | "function"
                | "[["
                | "]]"
                | "!"
                | "coproc"
                | "time"
        )
    }) {
        return None;
    }
    Some(parts)
}

#[cfg(test)]
mod skill_tests {
    use super::allows_skill_grant;

    #[test]
    fn injected_shell_grants_are_limited_in_the_closest_bare_repository() {
        let temporary = tempfile::tempdir().unwrap();
        let bare = temporary.path().join("bare");
        let nested = bare.join("nested");
        std::fs::create_dir_all(bare.join("refs")).unwrap();
        std::fs::write(bare.join("HEAD"), "ref: refs/heads/main").unwrap();
        std::fs::create_dir(&nested).unwrap();

        assert!(allows_skill_grant(&nested, "printf fixture"));
        assert!(!allows_skill_grant(&nested, "git status"));
        assert!(!allows_skill_grant(&nested, "printf $(pwd)"));
        std::fs::create_dir(nested.join(".git")).unwrap();
        assert!(allows_skill_grant(&nested, "git status"));
    }
}
