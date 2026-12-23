use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crossterm::style::Color;
use noa_code_tools::PermissionRules;
use reqwest::Url;
use tokio::process::Command;
use unicode_width::UnicodeWidthStr;

use super::{clip_with_ellipsis, issue_links, safe_text};

pub(crate) mod attached;

const MAX_BYTES: u64 = 1_048_576;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Location {
    pub(super) path: PathBuf,
    line: usize,
}

pub(super) struct Reference {
    pub(super) bytes: Range<usize>,
    pub(super) target: Arc<Target>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Hit {
    pub(super) cells: Range<usize>,
    pub(super) target: Arc<Target>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Target {
    Web(Url),
    File { location: Location, preview: bool },
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Links {
    pub(super) enabled: bool,
    pub(super) files: bool,
    pub(super) preview: bool,
    pub(super) streaming: bool,
}

#[derive(Default)]
pub(super) struct LinkMouse {
    hits: Vec<(u16, Hit)>,
    press: Option<(MouseEvent, Arc<Target>)>,
}

impl LinkMouse {
    pub(super) fn frame<'a>(&mut self, top: u16, rows: impl Iterator<Item = &'a [Hit]>) {
        self.hits.clear();
        self.hits.extend(rows.enumerate().flat_map(|(index, row)| {
            let y = top + index as u16;
            row.iter().cloned().map(move |hit| (y, hit))
        }));
    }

    pub(super) fn cancel(&mut self) {
        self.press = None;
    }

    pub(super) fn pointer(&mut self, event: MouseEvent, enabled: bool) -> Option<Arc<Target>> {
        if !enabled {
            self.cancel();
            return None;
        }
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let open = event.modifiers == open_modifier() && available();
                self.press = self
                    .target_at(event)
                    .filter(|target| {
                        open || event.modifiers.is_empty() && target.preview().is_some()
                    })
                    .map(|target| (event, target.clone()));
                None
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let (press, target) = self.press.take()?;
                ((press.column, press.row, press.modifiers)
                    == (event.column, event.row, event.modifiers)
                    && self.target_at(event) == Some(&target))
                .then_some(target)
            }
            MouseEventKind::Moved => None,
            _ => {
                self.cancel();
                None
            }
        }
    }

    fn target_at(&self, event: MouseEvent) -> Option<&Arc<Target>> {
        self.hits.iter().find_map(|(y, hit)| {
            (*y == event.row && hit.cells.contains(&usize::from(event.column)))
                .then_some(&hit.target)
        })
    }
}

pub(super) fn available() -> bool {
    std::env::var("TERM_PROGRAM").as_deref() != Ok("vscode")
}

fn open_modifier() -> KeyModifiers {
    if cfg!(target_os = "macos") {
        KeyModifiers::SUPER
    } else {
        KeyModifiers::CONTROL
    }
}

impl Target {
    pub(super) fn preview(&self) -> Option<&Location> {
        match self {
            Self::File {
                location,
                preview: true,
            } => Some(location),
            _ => None,
        }
    }

    pub(super) fn web(&self) -> Option<&str> {
        match self {
            Self::Web(url) => Some(url.as_str()),
            Self::File { .. } => None,
        }
    }

    pub(super) fn open(
        &self,
        resolve: impl FnOnce(&Path) -> io::Result<PathBuf>,
    ) -> io::Result<()> {
        match self {
            Self::Web(url) => open_browser(url),
            Self::File { location, .. } => reveal_file(&resolve(&location.path)?),
        }
    }
}

pub(super) fn open_browser(url: &Url) -> io::Result<()> {
    let mut command = Command::new(if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    });
    command.arg(url.as_str());
    launch(command)
}

pub(super) fn reveal_file(path: &Path) -> io::Result<()> {
    let command = if cfg!(target_os = "macos") {
        let mut command = Command::new("open");
        command.arg("-R").arg(path);
        command
    } else {
        let uri =
            Url::from_file_path(path).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut command = Command::new("dbus-send");
        command.args([
            "--session",
            "--print-reply",
            "--reply-timeout=3000",
            "--dest=org.freedesktop.FileManager1",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
            &format!("array:string:{}", uri.as_str().replace(',', "%2C")),
            "string:",
        ]);
        command
    };
    launch(command)
}

fn launch(mut command: Command) -> io::Result<()> {
    let mut child = command
        .env_remove("MCP_CLIENT_SECRET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    tokio::spawn(async move {
        if let Err(error) = child.wait().await {
            eprintln!("Cannot wait for desktop link opener: {error}");
        }
    });
    Ok(())
}

impl Location {
    fn parse(text: &str, explicit: bool) -> Option<Self> {
        let (path, line) = if let Some((path, line)) = text.rsplit_once("#L") {
            (path, line.parse::<usize>().ok()?.max(1))
        } else if let Some((before, last)) = text.rsplit_once(':') {
            let last = last.parse::<usize>().ok()?.max(1);
            before
                .rsplit_once(':')
                .map_or(Some((before, last)), |(path, line)| {
                    Some((path, line.parse::<usize>().ok()?.max(1)))
                })?
        } else {
            (text, 1)
        };
        if path.starts_with("//")
            || path.contains([':', '\\', '#', '?', '<', '>', '|'])
            || path.chars().any(char::is_control)
        {
            return None;
        }
        let file = Path::new(path);
        let name = file.file_name()?.to_str()?;
        if !explicit
            && !path.contains('/')
            && file.extension().is_none()
            && !matches!(name, "Makefile" | "Dockerfile" | "README" | "LICENSE")
        {
            return None;
        }
        Some(Self {
            path: file.to_owned(),
            line,
        })
    }
}

fn web_url(text: &str) -> Option<Url> {
    let (scheme, authority) = text.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || authority.starts_with('/')
        || text.contains(['\\', '<', '>', '"'])
        || text.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return None;
    }
    let url = Url::parse(text).ok()?;
    url.host().is_some().then_some(url)
}

pub(super) fn markdown_destination_end(text: &str) -> Option<usize> {
    let mut depth = 0;
    for (offset, character) in text.char_indices() {
        match character {
            '(' => depth += 1,
            ')' if depth == 0 => return Some(offset),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

fn trim_unmatched_closers(text: &str) -> &str {
    let pairs = [('(', ')'), ('[', ']'), ('{', '}')];
    if !text.ends_with([')', ']', '}']) {
        return text;
    }
    let mut excess = pairs.map(|(open, close)| {
        text.chars().fold(0isize, |balance, character| {
            balance + isize::from(character == close) - isize::from(character == open)
        })
    });
    text.trim_end_matches(|character| {
        let Some(index) = pairs.iter().position(|&(_, close)| close == character) else {
            return false;
        };
        if excess[index] <= 0 {
            return false;
        }
        excess[index] -= 1;
        true
    })
}

pub(super) fn references(
    text: &str,
    known: &[issue_links::Reference],
    links: Links,
) -> Vec<Reference> {
    if !links.enabled {
        return Vec::new();
    }
    let mut output = Vec::new();
    let mut occupied = BTreeMap::new();
    let mut add = |bytes: Range<usize>, excluded: Range<usize>, value: &str, explicit, files| {
        if occupied
            .range(..excluded.end)
            .next_back()
            .is_some_and(|(_, &end)| excluded.start < end)
        {
            return;
        }
        let target = web_url(value).map(Target::Web).or_else(|| {
            if links.files && files {
                Some(Target::File {
                    location: Location::parse(value, explicit)?,
                    preview: links.preview,
                })
            } else {
                None
            }
        });
        if explicit || target.is_some() {
            occupied.insert(excluded.start, excluded.end);
        }
        if let Some(target) = target {
            output.push(Reference {
                bytes,
                target: Arc::new(target),
            });
        }
    };
    let mut offset = 0;
    for logical in text.split_inclusive('\n') {
        let mut on_line = |bytes: Range<usize>, excluded: Range<usize>, value: &str, explicit| {
            add(
                offset + bytes.start..offset + bytes.end,
                offset + excluded.start..offset + excluded.end,
                value,
                explicit,
                true,
            );
        };
        let mut after = 0;
        for (separator, _) in logical.match_indices("](") {
            if separator < after {
                continue;
            }
            if let Some(start) = logical[after..separator]
                .rfind('[')
                .map(|start| after + start)
                && let Some(end) = markdown_destination_end(&logical[separator + 2..])
                && start + 1 < separator
            {
                let end = separator + 2 + end;
                on_line(
                    start + 1..separator,
                    start..end + 1,
                    logical[separator + 2..end].trim(),
                    true,
                );
                after = end + 1;
            } else {
                after = separator + 2;
            }
        }
        for delimiter in ['`', '"'] {
            let mut delimiters = logical.match_indices(delimiter);
            while let Some(((start, _), (end, _))) = delimiters.next().zip(delimiters.next()) {
                on_line(
                    start + 1..end,
                    start..end + 1,
                    &logical[start + 1..end],
                    false,
                );
            }
        }
        let mut start = 0;
        for raw in logical.split_inclusive(char::is_whitespace) {
            if links.streaming
                && offset + start + raw.len() == text.len()
                && !raw.ends_with(char::is_whitespace)
                && !(raw.starts_with('<') && raw.ends_with('>'))
            {
                break;
            }
            let trimmed = raw
                .trim_end()
                .trim_end_matches(['.', ',', ';', ':', '!', '>', '\'', '"', '`']);
            let value = trimmed.trim_start_matches(['(', '[', '{', '<', '\'', '"', '`']);
            let from = start + trimmed.len() - value.len();
            let value = trim_unmatched_closers(value);
            let bytes = from..from + value.len();
            on_line(bytes.clone(), bytes, value, false);
            start += raw.len();
        }
        offset += logical.len();
    }
    for link in known {
        add(
            link.span.clone(),
            link.span.clone(),
            &link.url,
            false,
            false,
        );
    }
    output.sort_unstable_by_key(|reference| reference.bytes.start);
    output
}

pub(super) struct Preview {
    name: String,
    lines: Vec<String>,
    top: usize,
    access: PreviewAccess,
}

enum PreviewAccess {
    Workspace {
        cwd: PathBuf,
        requested: PathBuf,
        actual: PathBuf,
        rules: Box<PermissionRules>,
    },
    Worker {
        _request: tokio::net::unix::pipe::Sender,
        response: File,
    },
}

impl PreviewAccess {
    fn permitted(&self) -> bool {
        match self {
            Self::Workspace {
                cwd,
                requested,
                actual,
                rules,
            } => rules
                .resolve_workspace_path(cwd, requested, &[])
                .is_ok_and(|path| path == *actual),
            Self::Worker { response, .. } => {
                let mut response = response;
                response
                    .read(&mut [0])
                    .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
            }
        }
    }
}

impl Preview {
    pub(super) fn open(cwd: &Path, rules: &PermissionRules, link: &Location) -> io::Result<Self> {
        let cwd = cwd.canonicalize()?;
        let output = crate::worktree::git(&cwd)
            .args(["rev-parse", "--show-toplevel"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()?;
        let root = output
            .stdout
            .strip_suffix(b"\n")
            .filter(|_| output.status.success())
            .map(|bytes| Path::new(OsStr::from_bytes(bytes)))
            .filter(|root| root.is_absolute() && cwd.starts_with(root))
            .ok_or_else(|| io::Error::other("File preview requires a Git working tree."))?;
        let mut rules = rules.clone();
        if !rules.isolated_worktree() {
            rules.restrict_worktree(root.to_owned());
        }
        let (file, requested) = rules.open_worktree_file(&cwd, &link.path)?;
        let actual = rules.resolve_workspace_path(&cwd, &requested, &[])?;
        let opened = file.metadata()?;
        let resolved = actual.symlink_metadata()?;
        if (opened.dev(), opened.ino()) != (resolved.dev(), resolved.ino()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::Error::other(
                "The file is larger than the 1 MiB preview limit.",
            ));
        }
        let text = std::str::from_utf8(&bytes)
            .ok()
            .filter(|text| !text.contains('\0'))
            .ok_or_else(|| io::Error::other("The file is not UTF-8 text."))?;
        let lines: Vec<_> = text
            .trim_start_matches('\u{feff}')
            .lines()
            .map(|line| safe_text(line).replace('\t', "    "))
            .collect();
        let top = link
            .line
            .saturating_sub(1)
            .min(lines.len().saturating_sub(1));
        let name = safe_text(
            &requested
                .strip_prefix(root)
                .unwrap_or(&requested)
                .to_string_lossy(),
        )
        .replace(['\n', '\t'], " ");
        Ok(Self {
            name,
            lines,
            top,
            access: PreviewAccess::Workspace {
                cwd,
                requested,
                actual,
                rules: Box::new(rules),
            },
        })
    }

    pub(super) fn permitted(&self) -> bool {
        self.access.permitted()
    }

    pub(super) fn scroll(&mut self, delta: isize) {
        self.top = self
            .top
            .saturating_add_signed(delta)
            .min(self.lines.len().saturating_sub(1));
    }

    pub(super) fn paint(
        &self,
        width: u16,
        height: u16,
        mut row: impl FnMut(u16, &str, Color) -> io::Result<()>,
    ) -> io::Result<()> {
        let width = usize::from(width);
        let title = clip_with_ellipsis(&format!("File · {}", self.name), width.saturating_sub(1));
        let title = format!(
            "{title}{}×",
            " ".repeat(width.saturating_sub(title.width() + 1))
        );
        row(0, &title, Color::Cyan)?;
        let grammar = super::syntax::for_path(&self.name)
            .filter(|_| super::terminal_options::options().code_highlighting)
            .filter(|_| super::colors_enabled());
        let digits = self.lines.len().to_string().len();
        for (offset, line) in self
            .lines
            .iter()
            .skip(self.top)
            .take(usize::from(height.saturating_sub(1)))
            .enumerate()
        {
            let number = self.top + offset + 1;
            let text = clip_with_ellipsis(&format!("{number:>digits$} │ {line}"), width);
            let text = match grammar {
                Some(grammar) => super::syntax::paint(&text, digits + 3, grammar, Color::White),
                None => text,
            };
            row(offset as u16 + 1, &text, Color::White)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_preview_matches_backticks_markdown_and_quoted_tool_arguments() {
        let text = concat!(
            "Read `src/one.rs:12:3`, [the guide](docs/my guide.md#L4), ",
            "and [notes.md online](https://example.test/notes.md).\n",
            "\"file_path\": \"src/two words.rs:9\""
        );
        let found: Vec<_> = references(
            text,
            &[],
            Links {
                enabled: true,
                files: true,
                preview: true,
                ..Links::default()
            },
        )
        .into_iter()
        .filter_map(|link| match link.target.as_ref() {
            Target::File { location, .. } => {
                Some((&text[link.bytes], location.path.clone(), location.line))
            }
            Target::Web(_) => None,
        })
        .collect();
        assert_eq!(
            found,
            [
                ("src/one.rs:12:3", "src/one.rs".into(), 12),
                ("the guide", "docs/my guide.md".into(), 4),
                ("src/two words.rs:9", "src/two words.rs".into(), 9),
            ]
        );
    }
}
