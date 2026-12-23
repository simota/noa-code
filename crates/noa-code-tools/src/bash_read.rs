use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::hooks::literal_command;
use crate::permissions::{Access, PermissionRules};
use crate::read_state::{self, FileStamp, ReadState};

pub(crate) struct BashRead {
    requested: PathBuf,
    path: PathBuf,
    version: FileStamp,
    state: Option<(ReadState, u64)>,
    output: ViewOutput,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub(crate) enum ViewOutput {
    Text,
    HeadTail { header: String },
    Ripgrep,
}

impl BashRead {
    pub(crate) fn start(
        command: &str,
        cwd: &Path,
        plugin_bins: &[PathBuf],
        rules: &PermissionRules,
    ) -> Option<Self> {
        let words = literal_command(command)?;
        let operand = file_operand(&words)?;
        let program = Path::new(&words[0]);
        if !program.is_absolute()
            && plugin_bins.iter().any(|bin| {
                bin.join(program)
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            })
        {
            return None;
        }
        let requested = cwd.join(operand);
        let path = requested.canonicalize().ok()?;
        if rules.read_access(&requested, &path, false) != Access::Allow {
            return None;
        }
        let state = read_state::current().map(|state| {
            let generation = state.generation();
            (state, generation)
        });
        let metadata = fs::metadata(&path).ok()?;
        if !metadata.is_file() || metadata.len() == 0 {
            return None;
        }
        let output = match words[0].rsplit('/').next()? {
            "head" | "tail" => ViewOutput::HeadTail {
                header: format!("==> {operand} <==\n"),
            },
            "rg" => ViewOutput::Ripgrep,
            _ => ViewOutput::Text,
        };
        Some(Self {
            requested,
            path,
            version: FileStamp::new(&metadata),
            state,
            output,
        })
    }

    pub(crate) fn output(&self) -> &ViewOutput {
        &self.output
    }

    pub(crate) fn finish(self, rules: &PermissionRules) -> Option<PathBuf> {
        if self.requested.canonicalize().ok()? != self.path
            || rules.read_access(&self.requested, &self.path, false) != Access::Allow
            || FileStamp::new(&fs::metadata(&self.path).ok()?) != self.version
        {
            return None;
        }
        if let Some((state, generation)) = self.state {
            state.record(generation, self.path.clone(), self.version, true);
        }
        Some(self.path)
    }
}

impl ViewOutput {
    pub(crate) fn printed_text(&self, stdout: &str) -> bool {
        match self {
            ViewOutput::Text => !stdout.is_empty(),
            ViewOutput::HeadTail { header } => {
                !stdout.strip_prefix(header).unwrap_or(stdout).is_empty()
            }
            ViewOutput::Ripgrep => stdout.lines().any(|line| {
                !(line.starts_with("binary file matches (found ") && line.ends_with(')'))
            }),
        }
    }
}

pub(crate) fn file_operand(words: &[String]) -> Option<&str> {
    let (program, args) = words.split_first()?;
    let program = program
        .strip_prefix("/usr/bin/")
        .or_else(|| program.strip_prefix("/bin/"))
        .unwrap_or(program);
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let file = match program {
        "sed" => sed_file(&args),
        "cat" => view_file(
            &args,
            "AbEnsTtuv",
            "",
            &[
                "number",
                "number-nonblank",
                "show-all",
                "show-ends",
                "show-nonprinting",
                "show-tabs",
                "squeeze-blank",
            ],
            &[],
        ),
        "head" | "tail" => view_file(
            &args,
            "qv",
            "nc",
            &["quiet", "silent", "verbose"],
            &["bytes", "lines"],
        ),
        "nl" => view_file(
            &args,
            "p",
            "bflnsvwi",
            &["no-renumber"],
            &[
                "body-numbering",
                "footer-numbering",
                "header-numbering",
                "line-increment",
                "number-format",
                "number-separator",
                "number-width",
                "starting-line-number",
                "join-blank-lines",
                "section-delimiter",
            ],
        ),
        "bat" | "batcat" => view_file(
            &args,
            "AnpP",
            "lr",
            &[
                "number",
                "plain",
                "show-all",
                "no-pager",
                "no-config",
                "no-git",
            ],
            &[
                "color",
                "decorations",
                "language",
                "line-range",
                "paging",
                "style",
                "theme",
                "wrap",
            ],
        ),
        "grep" | "egrep" | "fgrep" | "rg" => search_file(&args),
        _ => None,
    }?;
    (!file.is_empty() && file != "-").then_some(file)
}

fn sed_file<'a>(args: &[&'a str]) -> Option<&'a str> {
    let (script, files) = match args {
        ["-ne" | "-n", "-e", script, files @ ..] | ["-ne" | "-n", script, files @ ..] => {
            (*script, files)
        }
        _ => return None,
    };
    let address = script.strip_suffix('p')?;
    let is_address = |value: &str| {
        value == "$" || !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
    };
    if !address.split_once(',').map_or_else(
        || is_address(address),
        |(a, b)| is_address(a) && is_address(b),
    ) {
        return None;
    }
    match files {
        ["--", file] => Some(file),
        _ => single_file(files).filter(|file| !file.starts_with('-')),
    }
}

#[derive(Clone, Copy)]
struct ViewOptions<'a> {
    short_flags: &'a str,
    short_values: &'a str,
    long_flags: &'a [&'a str],
    long_values: &'a [&'a str],
}

fn view_file<'a>(
    args: &[&'a str],
    short_flags: &str,
    short_values: &str,
    long_flags: &[&str],
    long_values: &[&str],
) -> Option<&'a str> {
    let options = ViewOptions {
        short_flags,
        short_values,
        long_flags,
        long_values,
    };
    let (args, _, _) = options.consume(args)?;
    single_file(args)
}

fn search_file<'a>(args: &[&'a str]) -> Option<&'a str> {
    let options = ViewOptions {
        short_flags: "EFGHhIinovwxSsNua",
        short_values: "ABCem",
        long_flags: &[
            "extended-regexp",
            "fixed-strings",
            "basic-regexp",
            "no-filename",
            "with-filename",
            "ignore-case",
            "case-sensitive",
            "smart-case",
            "line-number",
            "no-line-number",
            "only-matching",
            "invert-match",
            "word-regexp",
            "line-regexp",
            "text",
            "no-ignore",
            "no-heading",
            "heading",
            "hidden",
            "column",
            "no-config",
        ],
        long_values: &[
            "after-context",
            "before-context",
            "context",
            "regexp",
            "max-count",
            "color",
            "colour",
        ],
    };
    let (args, explicit_pattern, after_separator) = options.consume(args)?;
    let files = if explicit_pattern {
        args
    } else {
        args.split_first()?.1
    };
    single_file(files).filter(|file| after_separator || !file.starts_with('-'))
}

impl ViewOptions<'_> {
    fn consume<'a, 'b>(&self, mut args: &'b [&'a str]) -> Option<(&'b [&'a str], bool, bool)> {
        let mut explicit_pattern = false;
        while let Some((&arg, rest)) = args.split_first() {
            if arg == "--" {
                return Some((rest, explicit_pattern, true));
            }
            if let Some(long) = arg.strip_prefix("--") {
                let (name, value) = long
                    .split_once('=')
                    .map_or((long, None), |(n, v)| (n, Some(v)));
                args = if self.long_values.contains(&name) {
                    explicit_pattern |= name == "regexp";
                    if value.is_some() {
                        rest
                    } else {
                        rest.split_first()?.1
                    }
                } else if value.is_none() && self.long_flags.contains(&name) {
                    rest
                } else {
                    return None;
                };
            } else if let Some(short) = arg.strip_prefix('-').filter(|arg| !arg.is_empty()) {
                args = rest;
                if self.short_values == "nc" && short.bytes().all(|byte| byte.is_ascii_digit()) {
                    continue;
                }
                let mut flags = short.chars();
                while let Some(flag) = flags.next() {
                    if self.short_values.contains(flag) {
                        explicit_pattern |= flag == 'e';
                        if flags.as_str().is_empty() {
                            args = args.split_first()?.1;
                        }
                        break;
                    }
                    if !self.short_flags.contains(flag) {
                        return None;
                    }
                }
            } else {
                break;
            }
        }
        Some((args, explicit_pattern, false))
    }
}

fn single_file<'a>(args: &[&'a str]) -> Option<&'a str> {
    match args {
        [file] => Some(file),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_file_view_operands_exclude_commands_that_can_print_non_text_results() {
        for (command, expected) in [
            ("bat --paging=never -n './space name'", Some("./space name")),
            ("batcat --line-range 1:4 fixture", Some("fixture")),
            (
                "rg --line-number -e 'foo.*' -e 'bar$' -- file",
                Some("file"),
            ),
            ("egrep --regexp=hi -C2 file", Some("file")),
            ("fgrep -- '-n' file", Some("file")),
            ("/bin/cat -- --file", Some("--file")),
            (r#"cat "a\q""#, Some(r"a\q")),
            ("cat ./a\\ b", Some("./a b")),
            ("cat 'a*'", Some("a*")),
            ("cat -- -", None),
            ("cat $FILE", None),
            ("cat file &", None),
            ("cat file\nfalse", None),
            ("cat < file", None),
            ("sed -ne '1,2p' file another", None),
            ("sed -n '1,2p;w output' file", None),
            ("tail -f file", None),
            ("grep -qn match file", None),
            ("grep -f expressions file", None),
            ("grep match --help", None),
            ("rg --count match file", None),
            ("rg --replace replacement match file", None),
        ] {
            let args = literal_command(command);
            assert_eq!(
                args.as_deref().and_then(file_operand),
                expected,
                "{command}"
            );
        }
    }
}
