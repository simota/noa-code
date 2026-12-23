use std::borrow::Cow;
use std::iter::Peekable;
use std::str::Chars;

use super::glob_matches;

pub(super) fn matches(pattern: &str, command: &str, powershell: bool) -> bool {
    let mut scan = Scan {
        powershell,
        ..Scan::default()
    };
    let parsed = scan.collect(&mut command.chars().peekable(), None, 0);
    parsed.is_none() || scan.matches(pattern)
}

fn canonical_pattern(pattern: &str) -> Cow<'_, str> {
    if let Some(prefix) = pattern.strip_suffix(":*") {
        Cow::Owned(format!("{prefix} *"))
    } else {
        Cow::Borrowed(pattern)
    }
}

fn bare_prefix(pattern: &str) -> Option<&str> {
    pattern
        .strip_suffix(" *")
        .filter(|head| !head.contains('*'))
}

pub(crate) fn command_text_matches(pattern: &str, command: &str) -> bool {
    let pattern = canonical_pattern(pattern);
    bare_prefix(&pattern) == Some(command) || glob_matches(&pattern, command, false)
}

pub fn literal_command(command: &str) -> Option<Vec<String>> {
    let mut scan = Scan {
        literal_only: true,
        ..Scan::default()
    };
    let command = command.trim_matches('\n');
    scan.collect(&mut command.chars().peekable(), None, 0)?;
    scan.literal_args.filter(|args| !args.is_empty())
}

pub fn shell_calls(command: &str) -> (Vec<Vec<String>>, bool) {
    let mut scan = Scan {
        trace_wrappers: true,
        calls: Some(Vec::new()),
        ..Scan::default()
    };
    let complete = scan
        .collect(&mut command.chars().peekable(), None, 0)
        .is_some();
    (scan.calls.expect("collecting shell calls"), complete)
}

pub type ShellAndLists = Vec<Vec<ShellStatement>>;

pub enum ShellStatement {
    Command {
        argv: Vec<String>,
        calls: Vec<Vec<String>>,
        substitutions: Vec<ShellAndLists>,
    },
    Subshell {
        lists: ShellAndLists,
        substitutions: Vec<ShellAndLists>,
    },
}

pub fn shell_and_lists(command: &str) -> Option<ShellAndLists> {
    let mut scan = Scan {
        trace_wrappers: true,
        and_lists: Some(vec![Vec::new()]),
        ..Scan::default()
    };
    scan.collect(&mut command.chars().peekable(), None, 0)?;
    scan.and_lists
}

pub(crate) struct RestrictedShell<'a> {
    command: &'a str,
    scan: Option<Scan>,
}

impl<'a> RestrictedShell<'a> {
    pub(crate) fn new(command: &'a str) -> Self {
        let mut scan = Scan {
            trace_wrappers: true,
            ..Scan::default()
        };
        let scan = scan
            .collect(&mut command.chars().peekable(), None, 0)
            .map(|()| scan);
        Self { command, scan }
    }

    pub(crate) fn matches(&self, pattern: &str) -> bool {
        pattern == self.command || self.scan.as_ref().is_none_or(|scan| scan.matches(pattern))
    }
}

#[derive(Default)]
struct Scan {
    commands: Vec<String>,
    calls: Option<Vec<Vec<String>>>,
    and_lists: Option<ShellAndLists>,
    powershell: bool,
    trace_wrappers: bool,
    expansion: bool,
    dynamic_executable: bool,
    literal_only: bool,
    literal_args: Option<Vec<String>>,
}

#[derive(Default)]
struct Command {
    args: Vec<String>,
    word: Option<String>,
    redirect: bool,
    subshell: Option<ShellAndLists>,
    substitutions: Vec<ShellAndLists>,
}

impl Command {
    fn push(&mut self, ch: char) {
        self.word.get_or_insert_with(String::new).push(ch);
    }

    fn finish_word(&mut self) {
        if let Some(word) = self.word.take()
            && !std::mem::take(&mut self.redirect)
        {
            self.args.push(word);
        }
    }

    fn take_args(&mut self) -> Option<Vec<String>> {
        self.finish_word();
        (!self.redirect).then(|| std::mem::take(&mut self.args))
    }

    fn has_statement(&mut self) -> bool {
        self.finish_word();
        !self.args.is_empty() || self.subshell.is_some() || !self.substitutions.is_empty()
    }
}

impl Scan {
    fn record_command(&mut self, args: &[&str], statement_calls: &mut Option<Vec<Vec<String>>>) {
        if let Some(calls) = statement_calls {
            calls.push(args.iter().map(|arg| (*arg).to_owned()).collect());
        } else {
            self.commands.push(args.join(" "));
            if let Some(calls) = &mut self.calls {
                calls.push(args.iter().map(|arg| (*arg).to_owned()).collect());
            }
        }
    }

    fn matches(&self, pattern: &str) -> bool {
        let pattern = canonical_pattern(pattern);
        let prefix = bare_prefix(&pattern);
        let name_pattern = prefix.unwrap_or(&pattern);
        self.dynamic_executable
            || self.expansion && name_pattern.contains(char::is_whitespace)
            || self.commands.iter().any(|command| {
                prefix.is_some_and(|prefix| glob_matches(prefix, command, self.powershell))
                    || glob_matches(&pattern, command, self.powershell)
            })
    }

    fn finish_command(&mut self, command: &mut Command) -> Option<()> {
        let argv = command.take_args()?;
        if self.literal_only {
            self.literal_args = Some(argv);
            return Some(());
        }
        if let Some(lists) = command.subshell.take() {
            if !argv.is_empty() {
                return None;
            }
            self.push_statement(ShellStatement::Subshell {
                lists,
                substitutions: std::mem::take(&mut command.substitutions),
            });
            return Some(());
        }
        let mut statement_calls = self.and_lists.as_ref().map(|_| Vec::new());
        let args = argv
            .iter()
            .skip_while(|word| !self.powershell && assignment(word));
        let args: Vec<_> = args.map(String::as_str).collect();
        if let Some(executable) = args.first().copied() {
            if matches!(
                executable,
                "if" | "then"
                    | "elif"
                    | "else"
                    | "fi"
                    | "while"
                    | "until"
                    | "for"
                    | "select"
                    | "coproc"
                    | "do"
                    | "done"
                    | "case"
                    | "esac"
                    | "function"
                    | "{"
                    | "}"
                    | "[["
                    | "time"
                    | "!"
            ) {
                return None;
            }
            self.dynamic_executable |= self.expansion && executable.contains('$');
            self.record_command(&args, &mut statement_calls);
            if self.trace_wrappers {
                let mut inner = args.as_slice();
                while let Some(next) = wrapped_command(inner)? {
                    inner = next;
                    if let Some(executable) = inner.first() {
                        self.dynamic_executable |=
                            executable.contains(['$', '*', '?', '[', '{', '~']);
                        self.record_command(inner, &mut statement_calls);
                    }
                }
                self.dynamic_executable |= executable.contains(['*', '?', '[', '{', '~']);
            }
        }
        if let Some(calls) = statement_calls
            && (!argv.is_empty() || !command.substitutions.is_empty())
        {
            self.push_statement(ShellStatement::Command {
                argv,
                calls,
                substitutions: std::mem::take(&mut command.substitutions),
            });
        }
        Some(())
    }

    fn push_statement(&mut self, statement: ShellStatement) {
        self.and_lists
            .as_mut()
            .expect("collecting shell lists")
            .last_mut()
            .expect("active shell list")
            .push(statement);
    }

    fn collect_subshell(
        &mut self,
        chars: &mut Peekable<Chars<'_>>,
        depth: usize,
    ) -> Option<ShellAndLists> {
        let parent = self.and_lists.replace(vec![Vec::new()]);
        let result = self.collect(chars, Some(')'), depth + 1);
        let subshell = std::mem::replace(&mut self.and_lists, parent);
        result?;
        subshell
    }

    fn collect(
        &mut self,
        chars: &mut Peekable<Chars<'_>>,
        end: Option<char>,
        depth: usize,
    ) -> Option<()> {
        if depth >= 32 {
            return None;
        }
        let mut command = Command::default();
        let mut quote = None;
        let mut pending_and = false;
        while let Some(ch) = chars.next() {
            if quote == Some(ch) {
                quote = None;
            } else if quote == Some('\'') {
                command.push(ch);
            } else if quote.is_none() && end == Some(ch) {
                if pending_and && !command.has_statement() {
                    return None;
                }
                return self.finish_command(&mut command);
            } else if ch == if self.powershell { '`' } else { '\\' } {
                let next = chars.next()?;
                if next != '\n' {
                    if (self.literal_only || self.and_lists.is_some())
                        && quote == Some('"')
                        && !matches!(next, '$' | '`' | '"' | '\\')
                    {
                        command.push(ch);
                    }
                    command.push(next);
                }
            } else if ch == '$' {
                if self.literal_only {
                    return None;
                }
                self.expansion = true;
                command.push(ch);
                if chars.next_if_eq(&'(').is_some() {
                    if chars.peek() == Some(&'(') {
                        return None;
                    }
                    if self.and_lists.is_some() {
                        command
                            .substitutions
                            .push(self.collect_subshell(chars, depth)?);
                    } else {
                        self.collect(chars, Some(')'), depth + 1)?;
                    }
                    command.push('(');
                    command.push(')');
                }
            } else if ch == '`' && !self.powershell {
                if self.literal_only || self.and_lists.is_some() {
                    return None;
                }
                self.expansion = true;
                self.collect(chars, Some('`'), depth + 1)?;
                command.push('$');
                command.push('(');
                command.push(')');
            } else if quote.is_some() {
                command.push(ch);
            } else {
                match ch {
                    ';' | '\n' | '|' | '&' | '(' | ')' | '<' | '>' | '#' | '*' | '?' | '['
                    | '{' | '}' | '~' | '\0'
                        if self.literal_only =>
                    {
                        return None;
                    }
                    '\'' | '"' => {
                        quote = Some(ch);
                        command.word.get_or_insert_with(String::new);
                    }
                    '&' if self.and_lists.is_some() && chars.next_if_eq(&'&').is_some() => {
                        if !command.has_statement() {
                            return None;
                        }
                        self.finish_command(&mut command)?;
                        pending_and = true;
                    }
                    ';' | '\n' if self.and_lists.is_some() => {
                        if !command.has_statement() && pending_and {
                            if ch == '\n' {
                                continue;
                            }
                            return None;
                        }
                        self.finish_command(&mut command)?;
                        self.and_lists.as_mut()?.push(Vec::new());
                        pending_and = false;
                    }
                    '(' if self.and_lists.is_some() => {
                        if command.has_statement() || command.redirect || chars.peek() == Some(&'(')
                        {
                            return None;
                        }
                        command.subshell = Some(self.collect_subshell(chars, depth)?);
                    }
                    '|' | '&' | ')' | '\0' if self.and_lists.is_some() => {
                        return None;
                    }
                    ';' | '\n' | '|' | '&' => self.finish_command(&mut command)?,
                    '(' if command.args.is_empty() && command.word.is_none() => {
                        self.collect(chars, Some(')'), depth + 1)?;
                    }
                    '(' | ')' => return None,
                    '#' if command.word.is_none() => {
                        while chars.next_if(|ch| *ch != '\n').is_some() {}
                    }
                    '>' | '<' => {
                        if ch == '<' && chars.peek() == Some(&'<') {
                            return None;
                        }
                        if command.word.as_deref().is_some_and(|word| {
                            !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit())
                        }) {
                            command.word.take();
                        }
                        command.finish_word();
                        chars.next_if(|next| matches!(*next, '>' | '&' | '|'));
                        command.redirect = true;
                    }
                    ch if if self.literal_only {
                        matches!(ch, ' ' | '\t')
                    } else {
                        ch.is_whitespace()
                    } =>
                    {
                        command.finish_word()
                    }
                    _ => command.push(ch),
                }
            }
        }
        (end.is_none() && quote.is_none()).then_some(())?;
        if pending_and && !command.has_statement() {
            return None;
        }
        self.finish_command(&mut command)
    }
}

fn wrapped_command<'a, 'b>(args: &'a [&'b str]) -> Option<Option<&'a [&'b str]>> {
    let inner = match args {
        ["command", "-v" | "-V", ..] => return Some(None),
        ["xargs", option, ..] if option.starts_with('-') => return Some(None),
        ["command", "-p", rest @ ..] | ["nice", "-n", _, rest @ ..] => rest,
        [
            "command" | "builtin" | "noglob" | "nohup" | "nice" | "xargs",
            rest @ ..,
        ] => rest,
        ["timeout", duration, rest @ ..] if !duration.starts_with('-') => rest,
        ["timeout" | "stdbuf", ..] => return None,
        _ => return Some(None),
    };
    let inner = inner.strip_prefix(&["--"]).unwrap_or(inner);
    (!inner.first().is_some_and(|arg| arg.starts_with('-'))).then_some(Some(inner))
}

fn assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_')
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn shell_patterns_follow_command_boundaries_and_expand_only_when_needed() {
        for (pattern, command, expected) in [
            ("git *", "GIT_PAGER='more content' git log", true),
            ("git *", "npm test && git push", true),
            ("git *", "echo '`git log`'", false),
            ("git *", "echo \"$(git log)\"", true),
            ("git *", "echo `git log`", true),
            ("git *", "echo $(date)", false),
            ("git push *", "echo $(date)", true),
            ("git push *", "echo '$label'", false),
            ("git log", "git log 2>/dev/null", true),
            ("git:*", "git", true),
            ("ls *", "lsof", false),
            ("* --help *", "npm --help", false),
            ("git *", "echo 'a; git log'", false),
            ("git *", "cat <<EOF\ngit log\nEOF", true),
        ] {
            assert_eq!(
                matches(pattern, command, false),
                expected,
                "{pattern} / {command}"
            );
        }
    }
}
