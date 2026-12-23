use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};

use crossterm::style::Color;
use serde_json::Value;

pub(crate) const KEY: &str = "spellcheck";
const CHECKERS: [&str; 3] = ["aspell", "hunspell", "ispell"];

static ACTIVE: OnceLock<SpellCheck> = OnceLock::new();

pub(crate) struct SpellCheck {
    words: Sender<String>,
    known: Arc<Mutex<HashMap<String, Option<bool>>>>,
    color: Option<Color>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Config {
    checker: Option<String>,
    language: Option<String>,
    color: Option<Color>,
}

impl Config {
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        if value.get("enabled").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let checker = value
            .get("checker")
            .and_then(Value::as_str)
            .unwrap_or("auto");
        let checker = match checker {
            "auto" => None,
            name if CHECKERS.contains(&name) => Some(name.to_owned()),
            _ => return None,
        };
        Some(Self {
            checker,
            language: value
                .get("language")
                .and_then(Value::as_str)
                .filter(|language| {
                    !language.is_empty()
                        && language
                            .chars()
                            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
                })
                .map(str::to_owned),
            color: value
                .get("color")
                .and_then(Value::as_str)
                .and_then(super::theme::parse_color),
        })
    }

    fn arguments(&self, checker: &str) -> Vec<String> {
        let mut arguments = vec!["-a".to_owned()];
        if let Some(language) = &self.language {
            if checker == "aspell" {
                arguments.push(format!("--lang={language}"));
            } else {
                arguments.extend(["-d".to_owned(), language.clone()]);
            }
        }
        arguments
    }
}

pub(crate) fn start(config: Config) {
    let candidates: Vec<&str> = match &config.checker {
        Some(name) => vec![name.as_str()],
        None => CHECKERS.to_vec(),
    };
    let spawned = candidates.into_iter().find_map(|checker| {
        let arguments = config.arguments(checker);
        Checker::spawn(checker, &arguments).ok()
    });
    if let Some(checker) = spawned {
        let _ = ACTIVE.set(SpellCheck::run(checker, config.color));
    }
}

pub(super) fn mark(line: &str) -> Cow<'_, str> {
    match ACTIVE.get() {
        Some(spell) => spell.mark(line),
        None => Cow::Borrowed(line),
    }
}

struct Checker {
    _child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Checker {
    fn spawn(program: &str, arguments: &[String]) -> std::io::Result<Self> {
        let mut child = Command::new(program)
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let input = child.stdin.take().expect("piped stdin");
        let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut banner = String::new();
        if output.read_line(&mut banner)? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        Ok(Self {
            _child: child,
            input,
            output,
        })
    }

    fn misspelled(&mut self, word: &str) -> std::io::Result<Option<bool>> {
        writeln!(self.input, "^{word}")?;
        self.input.flush()?;
        let mut verdict = None;
        loop {
            let mut line = String::new();
            if self.output.read_line(&mut line)? == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            let line = line.trim_end();
            if line.is_empty() {
                return Ok(verdict);
            }
            verdict = verdict.or(reply(line));
        }
    }
}

fn reply(line: &str) -> Option<bool> {
    match line.chars().next()? {
        '*' | '+' | '-' => Some(false),
        '&' | '#' | '?' => Some(true),
        _ => None,
    }
}

impl SpellCheck {
    fn run(mut checker: Checker, color: Option<Color>) -> Self {
        let (words, queue) = mpsc::channel::<String>();
        let known = Arc::new(Mutex::new(HashMap::new()));
        let results = known.clone();
        std::thread::spawn(move || {
            for word in queue {
                let Ok(verdict) = checker.misspelled(&word) else {
                    break;
                };
                results
                    .lock()
                    .expect("spelling cache")
                    .insert(word, verdict);
            }
        });
        Self {
            words,
            known,
            color,
        }
    }

    fn mark<'a>(&self, line: &'a str) -> Cow<'a, str> {
        let mut known = self.known.lock().expect("spelling cache");
        let mut misspelled = Vec::new();
        for (start, word) in words(line) {
            match known.get(word) {
                Some(Some(true)) => misspelled.push(start..start + word.len()),
                Some(_) => {}
                None => {
                    known.insert(word.to_owned(), None);
                    let _ = self.words.send(word.to_owned());
                }
            }
        }
        underline(line, &misspelled, self.color)
    }
}

fn words(line: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut start = None;
    line.char_indices()
        .chain(std::iter::once((line.len(), ' ')))
        .filter_map(move |(index, ch)| {
            let letter = ch.is_alphabetic() || ch == '\'' && start.is_some();
            match (letter, start) {
                (true, None) => {
                    start = Some(index);
                    None
                }
                (false, Some(begin)) => {
                    start = None;
                    let word = line[begin..index].trim_end_matches('\'');
                    (word.chars().count() >= 2).then_some((begin, word))
                }
                _ => None,
            }
        })
}

fn underline<'a>(
    line: &'a str,
    ranges: &[std::ops::Range<usize>],
    color: Option<Color>,
) -> Cow<'a, str> {
    if ranges.is_empty() {
        return Cow::Borrowed(line);
    }
    let open = match color {
        Some(color) => format!(
            "\x1b[4m\x1b[{}m",
            crossterm::style::Colored::UnderlineColor(color)
        ),
        None => "\x1b[4m".to_owned(),
    };
    let close = if color.is_some() {
        "\x1b[59m\x1b[24m"
    } else {
        "\x1b[24m"
    };
    let mut marked = String::with_capacity(line.len() + ranges.len() * 12);
    let mut cursor = 0;
    for range in ranges {
        marked.push_str(&line[cursor..range.start]);
        marked.push_str(&open);
        marked.push_str(&line[range.clone()]);
        marked.push_str(close);
        cursor = range.end;
    }
    marked.push_str(&line[cursor..]);
    Cow::Owned(marked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn configuration_needs_enabled_true_and_a_known_checker() {
        assert_eq!(Config::parse(&json!({"language": "en_GB"})), None);
        assert_eq!(
            Config::parse(&json!({"enabled": true, "checker": "vim"})),
            None
        );
        let config = Config::parse(&json!({"enabled": true, "language": "en_GB"})).unwrap();
        assert_eq!(config.checker, None);
        assert_eq!(config.arguments("aspell"), ["-a", "--lang=en_GB"]);
        assert_eq!(config.arguments("hunspell"), ["-a", "-d", "en_GB"]);
        let unsafe_language =
            Config::parse(&json!({"enabled": true, "language": "en;rm"})).unwrap();
        assert_eq!(unsafe_language.arguments("ispell"), ["-a"]);
    }

    #[test]
    fn pipe_replies_mark_misses_and_words_skip_single_letters() {
        assert_eq!(reply("*"), Some(false));
        assert_eq!(reply("& teh 3 0: the, ten, tea"), Some(true));
        assert_eq!(reply("# qzx 0"), Some(true));
        assert_eq!(reply("@(#) International Ispell"), None);
        let found: Vec<_> = words("I don't teh-code 42").collect();
        assert_eq!(found, [(2, "don't"), (8, "teh"), (12, "code")]);
        assert_eq!(
            underline("a teh b", std::slice::from_ref(&(2..5)), None),
            "a \x1b[4mteh\x1b[24m b"
        );
    }

    #[test]
    fn a_pipe_mode_checker_reports_misspelled_words() {
        let script = concat!(
            "echo '@(#) fixture checker'; ",
            "while read -r line; do ",
            "case \"$line\" in *teh*) echo '& teh 1 0: the';; *) echo '*';; esac; ",
            "echo; done"
        );
        let arguments = ["-c".to_owned(), script.to_owned()];
        let mut checker = Checker::spawn("sh", &arguments).unwrap();
        assert_eq!(checker.misspelled("teh").unwrap(), Some(true));
        assert_eq!(checker.misspelled("the").unwrap(), Some(false));
        let spell = SpellCheck::run(checker, None);
        assert_eq!(spell.mark("fix teh bug"), "fix teh bug");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while spell.mark("fix teh bug") == "fix teh bug" {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(spell.mark("fix teh bug"), "fix \x1b[4mteh\x1b[24m bug");
    }
}
