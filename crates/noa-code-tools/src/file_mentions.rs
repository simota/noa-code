use std::collections::BTreeSet;
use std::fs;
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use noa_code_core::{Block, ToolResultPart};
use regex::Regex;
use tokio::fs::File;
use tokio::io::AsyncReadExt;

use crate::permissions::WorkspaceReadEntry;
use crate::read_page::ReadPage;
use crate::{
    PermissionRules, READ_WHOLE_FILE_BYTES, default_read_tokens, read_image, read_pdf,
    text_encoding::Encoding,
};

const DIRECTORY_LIST_LIMIT: usize = 200;
const COMPLETION_LIMIT: usize = 8;
const COMPLETION_SCAN_LIMIT: usize = 2048;

pub enum Attachment {
    File(Block),
    Directory(String),
    Lines {
        first: usize,
        last: usize,
        contents: String,
    },
}

static REFERENCES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?:^|[\s(\[{\x60])@(?:"([^"\r\n]+)"|'([^'\r\n]+)'|((?:\\[^\r\n]|[^\s<>"'\x60\\])+))"#,
    )
    .expect("file mention pattern")
});

static PARTIAL_REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?:^|[\s(\[{\x60])(@)(?:"([^"\r\n]*)|'([^'\r\n]*)|((?:\\[^\r\n]|[^\s<>"'\x60\\])*))\z"#,
    )
    .expect("partial file mention pattern")
});

pub fn completion_query(draft: &str) -> Option<(&str, String)> {
    let captures = PARTIAL_REFERENCE.captures(draft)?;
    let quoted = captures.get(2).or_else(|| captures.get(3));
    let input = quoted.or_else(|| captures.get(4))?.as_str();
    let query = if quoted.is_some() {
        input.to_owned()
    } else {
        unescape(input)
    };
    if query.chars().any(char::is_control)
        || quoted.is_none()
            && query
                .split_once(':')
                .is_some_and(|(root, _)| !root.contains('/'))
    {
        return None;
    }
    Some((&draft[..captures.get(1)?.start()], query))
}

pub fn completion_paths(
    cwd: &Path,
    query: &str,
    permissions: &PermissionRules,
    launch_roots: &[(PathBuf, PathBuf)],
    respect_gitignore: bool,
) -> Vec<String> {
    let (prefix, needle) = query
        .rfind('/')
        .map_or(("", query), |at| query.split_at(at + 1));
    let parent = if prefix.is_empty() {
        Path::new(".")
    } else {
        Path::new(prefix)
    };
    let mut roots = vec![(parent.to_owned(), prefix.to_owned())];
    if prefix.is_empty() && !needle.is_empty() {
        roots.extend(
            permissions
                .additional_directories()
                .into_iter()
                .map(|root| {
                    let name = format!("{}/", root.display());
                    (root, name)
                }),
        );
    }
    let needle = needle.to_lowercase();
    let mut best = BTreeSet::new();
    for (path, prefix) in roots {
        let Ok(root) = permissions.resolve_workspace_entry(cwd, &path, launch_roots) else {
            continue;
        };
        if !root.metadata.is_dir() {
            continue;
        }
        let roots = launch_roots.to_vec();
        let cwd_owned = cwd.to_owned();
        let actual = root.actual.clone();
        let requested = root.requested.clone();
        let policy = permissions.clone();
        let narrow = query.contains('/') || needle.is_empty();
        let mut walk = ignore::WalkBuilder::new(&root.actual);
        walk.hidden(!needle.starts_with('.'))
            .git_ignore(respect_gitignore)
            .git_global(respect_gitignore)
            .git_exclude(respect_gitignore)
            .max_depth(narrow.then_some(1))
            .sort_by_file_path(std::path::Path::cmp)
            .filter_entry(move |entry| {
                if entry.depth() == 0 || !entry.file_type().is_some_and(|ty| ty.is_dir()) {
                    return true;
                }
                entry
                    .path()
                    .strip_prefix(&actual)
                    .ok()
                    .is_some_and(|suffix| {
                        policy
                            .resolve_workspace_entry(&cwd_owned, &requested.join(suffix), &roots)
                            .is_ok()
                    })
            });
        for entry in walk
            .build()
            .filter_map(Result::ok)
            .take(COMPLETION_SCAN_LIMIT)
            .skip(1)
        {
            let Ok(relative) = entry.path().strip_prefix(&root.actual) else {
                continue;
            };
            let Some(relative_name) = relative
                .to_str()
                .filter(|text| !text.chars().any(char::is_control))
            else {
                continue;
            };
            let Some(name) = relative.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(rank) = completion_rank(
                &name.to_lowercase(),
                &relative_name.to_lowercase(),
                &needle,
                narrow,
            ) else {
                continue;
            };
            let Ok(allowed) = permissions.resolve_workspace_entry(
                cwd,
                &root.requested.join(relative),
                launch_roots,
            ) else {
                continue;
            };
            let suffix = if allowed.metadata.is_dir() { "/" } else { "" };
            let candidate = format!("{prefix}{relative_name}{suffix}");
            best.insert((rank, entry.depth(), candidate));
            if best.len() > COMPLETION_LIMIT {
                best.pop_last();
            }
        }
    }
    best.into_iter()
        .map(|(_, _, candidate)| candidate)
        .collect()
}

fn completion_rank(name: &str, relative: &str, needle: &str, narrow: bool) -> Option<u8> {
    if name.starts_with(needle) {
        Some(0)
    } else if narrow {
        None
    } else if relative.contains(needle) {
        Some(1)
    } else {
        let mut chars = relative.chars();
        needle
            .chars()
            .all(|ch| chars.by_ref().any(|next| next == ch))
            .then_some(2)
    }
}

pub fn format_completion(path: &str) -> String {
    let mut token = String::from("@");
    if path
        .split_once(':')
        .is_some_and(|(head, _)| !head.contains('/'))
    {
        token.push_str("./");
    }
    for ch in path.chars() {
        if ch.is_whitespace() || matches!(ch, '\\' | '"' | '\'' | '<' | '>' | '\x60') {
            token.push('\\');
        }
        token.push(ch);
    }
    if !path.ends_with('/') {
        token.push(' ');
    }
    token
}

pub fn format_line_reference(path: &str, first: usize, last: usize) -> String {
    let name = if first == last {
        format!("{path}#L{first}")
    } else {
        format!("{path}#L{first}-{last}")
    };
    format_completion(&name)
}

pub fn references(text: &str) -> impl Iterator<Item = (String, bool)> + '_ {
    REFERENCES.captures_iter(text).filter_map(|captures| {
        let quoted = captures.get(1).or_else(|| captures.get(2));
        let raw = quoted.or_else(|| captures.get(3))?.as_str();
        let path = if quoted.is_some() {
            raw.to_owned()
        } else {
            unescape(raw)
        };
        let is_resource = quoted.is_none()
            && path
                .split_once(':')
                .is_some_and(|(prefix, _)| !prefix.contains('/'));
        (!path.chars().any(char::is_control) && !is_resource).then_some((path, quoted.is_some()))
    })
}

fn unescape(value: &str) -> String {
    let mut chars = value.chars();
    let mut unescaped = String::with_capacity(value.len());
    while let Some(ch) = chars.next() {
        unescaped.push(if ch == '\\' {
            chars.next().unwrap_or(ch)
        } else {
            ch
        });
    }
    unescaped
}

pub async fn load(
    cwd: &Path,
    path: &Path,
    permissions: &PermissionRules,
    launch_roots: &[(PathBuf, PathBuf)],
) -> Option<(PathBuf, Attachment)> {
    let (file, entry) = match permissions.open_workspace_entry(cwd, path, launch_roots) {
        Ok(open) => open,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let (path, first, last) = line_reference(path.to_str()?)?;
            let (file, entry) = permissions
                .open_workspace_entry(cwd, Path::new(path), launch_roots)
                .ok()?;
            return load_lines(file, entry, first, last).await;
        }
        Err(_) => return None,
    };
    if entry.metadata.is_dir() {
        let contents = list_directory(cwd, &file, &entry, permissions, launch_roots).ok()?;
        return Some((entry.requested, Attachment::Directory(contents)));
    }
    let size = entry.metadata.len();
    let path = entry.requested;
    let file = File::from_std(file);
    let media = if read_pdf::is_pdf(&path) {
        read_pdf::read(&path, file, size, None).await.ok()?
    } else if let Some(format) = read_image::Format::from_path(&path) {
        read_image::read(file, size, format).await.ok()?
    } else {
        let limit = READ_WHOLE_FILE_BYTES as u64;
        if size > limit {
            return None;
        }
        let mut reader = file.take(limit + 1);
        let mut contents = String::new();
        Encoding::decode_chunks(&mut reader, |chunk| contents.push_str(chunk))
            .await
            .ok()?;
        if reader.limit() == 0 || contents.len() > default_read_tokens().saturating_mul(4) {
            return None;
        }
        return Some((path, Attachment::File(Block::Text(contents))));
    };
    let [part] = media.parts.into_vec().try_into().ok()?;
    let block = match part {
        ToolResultPart::Image(image) => Block::Image(image),
        ToolResultPart::Pdf(pdf) => Block::Pdf(pdf),
        ToolResultPart::Text(_)
        | ToolResultPart::McpServerError
        | ToolResultPart::Warning(_)
        | ToolResultPart::InvokedSkill(_) => {
            return None;
        }
    };
    Some((path, Attachment::File(block)))
}

fn line_reference(text: &str) -> Option<(&str, usize, usize)> {
    let (path, range) = text.rsplit_once('#')?;
    let range = range.strip_prefix('L').unwrap_or(range);
    let (first, last) = range.split_once('-').unwrap_or((range, range));
    let first: usize = first.parse().ok()?;
    let last = last.strip_prefix('L').unwrap_or(last).parse().ok()?;
    (!path.is_empty() && first > 0 && first <= last).then_some((path, first, last))
}

async fn load_lines(
    file: fs::File,
    entry: WorkspaceReadEntry,
    first: usize,
    last: usize,
) -> Option<(PathBuf, Attachment)> {
    if !entry.metadata.is_file()
        || read_pdf::is_pdf(&entry.requested)
        || read_image::Format::from_path(&entry.requested).is_some()
    {
        return None;
    }
    let budget = default_read_tokens().saturating_mul(4);
    let mut page = ReadPage::new(first, last - first + 1, budget, false, false);
    let file = File::from_std(file).take(entry.metadata.len().saturating_add(1));
    Encoding::decode_chunks_while(file, |text| {
        page.push(text);
        page.needs_input()
    })
    .await
    .ok()?;
    page.finish();
    (!page.file_lines.is_empty()).then(|| {
        (
            entry.requested,
            Attachment::Lines {
                first,
                last: page.last_line(),
                contents: page.output,
            },
        )
    })
}

fn list_directory(
    cwd: &Path,
    directory: &fs::File,
    entry: &WorkspaceReadEntry,
    permissions: &PermissionRules,
    launch_roots: &[(PathBuf, PathBuf)],
) -> io::Result<String> {
    #[cfg(target_os = "linux")]
    let source = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    #[cfg(not(target_os = "linux"))]
    let source = entry.actual.clone();

    let mut names = BTreeSet::new();
    let mut omitted = 0;
    for child in fs::read_dir(source)? {
        let name = child?.file_name();
        let Ok(name) = name.into_string() else {
            continue;
        };
        if name.chars().any(char::is_control) {
            continue;
        }
        if let Ok(child) =
            permissions.resolve_workspace_entry(cwd, &entry.requested.join(&name), launch_roots)
        {
            names.insert(if child.metadata.is_dir() {
                format!("{name}/")
            } else {
                name
            });
            if names.len() > DIRECTORY_LIST_LIMIT {
                names.pop_last();
                omitted += 1;
            }
        }
    }
    let current = permissions.resolve_workspace_entry(cwd, &entry.requested, launch_roots)?;
    let opened = directory.metadata()?;
    if current.actual != entry.actual
        || current.metadata.dev() != opened.dev()
        || current.metadata.ino() != opened.ino()
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut listing = names.into_iter().collect::<Vec<_>>().join("\n");
    if omitted > 0 {
        listing.push_str(&format!("\n[{omitted} more entries]"));
    }
    Ok(listing)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn local_file_mentions_preserve_spaces_and_leave_mcp_resources_and_email_untouched() {
        let references = super::references(
            r#"See @"with spaces.gif" @other\ name.pdf (@note.txt) @example:docs://guide name@example.test "#,
        )
        .collect::<Vec<_>>();
        assert_eq!(
            references,
            [
                ("with spaces.gif".into(), true),
                ("other name.pdf".into(), false),
                ("note.txt)".into(), false),
            ]
        );
    }

    #[tokio::test]
    async fn ranged_mentions_attach_only_requested_lines_and_preserve_literal_hash_paths() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().canonicalize().unwrap();
        let file = cwd.join("draft notes.txt");
        Encoding::Utf16Le
            .write(
                fs::File::create(&file).unwrap(),
                "before\r\n選択\r\nnext\r\nafter",
            )
            .unwrap();
        let rules = PermissionRules::default();
        let reference = format_line_reference("draft notes.txt", 2, 3);
        let (path, _) = references(&reference).next().unwrap();
        let (
            resolved,
            Attachment::Lines {
                first,
                last,
                contents,
            },
        ) = load(&cwd, Path::new(&path), &rules, &[]).await.unwrap()
        else {
            panic!("expected line attachment");
        };
        assert_eq!((resolved, first, last), (file, 2, 3));
        assert_eq!(contents, "2\t選択\n3\tnext\n");
        assert!(
            load(&cwd, Path::new("draft notes.txt#L0"), &rules, &[])
                .await
                .is_none()
        );
        assert!(
            load(&cwd, Path::new("draft notes.txt#L100"), &rules, &[])
                .await
                .is_none()
        );

        let literal = cwd.join("draft notes.txt#L2-3");
        fs::write(&literal, "literal filename").unwrap();
        let (_, Attachment::File(Block::Text(text))) =
            load(&cwd, &literal, &rules, &[]).await.unwrap()
        else {
            panic!("expected the exact filename");
        };
        assert_eq!(text, "literal filename");
    }

    #[tokio::test]
    async fn directory_mention_lists_direct_permitted_entries_without_reading_their_bodies() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = workspace.path().canonicalize().unwrap();
        let reports = cwd.join("reports");
        fs::create_dir_all(reports.join("archive")).unwrap();
        fs::write(reports.join("current.md"), "Content stays in the file.").unwrap();
        fs::write(reports.join("private.md"), "Denied content.").unwrap();
        fs::write(
            reports.join("archive/old.md"),
            "The listing does not descend.",
        )
        .unwrap();
        let external = tempfile::tempdir().unwrap();
        fs::write(external.path().join("external.md"), "Out of scope.").unwrap();
        std::os::unix::fs::symlink(
            external.path().join("external.md"),
            reports.join("external.md"),
        )
        .unwrap();
        let settings = json!({"permissions":{"deny":["Read(./reports/private.md)"]}});
        let mut rules = PermissionRules::default();
        rules
            .add_settings(&cwd, &cwd, true, settings.as_object().unwrap())
            .unwrap();
        let (path, attachment) = load(&cwd, Path::new("reports/"), &rules, &[])
            .await
            .unwrap();
        assert_eq!(path, reports);
        let Attachment::Directory(entries) = attachment else {
            panic!("expected a directory listing")
        };
        assert_eq!(entries, "archive/\ncurrent.md");
    }

    #[test]
    fn path_completion_respects_read_denials_and_the_gitignore_setting() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = workspace.path().canonicalize().unwrap();
        fs::create_dir(cwd.join(".git")).unwrap();
        fs::write(cwd.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(cwd.join(".gitignore"), "source/cache.md\n").unwrap();
        fs::create_dir(cwd.join("source")).unwrap();
        for name in ["cache.md", "catalog.md", "private.md"] {
            fs::write(cwd.join("source").join(name), "").unwrap();
        }
        let settings = json!({"permissions":{"deny":["Read(./source/private.md)"]}});
        let mut rules = PermissionRules::default();
        rules
            .add_settings(&cwd, &cwd, true, settings.as_object().unwrap())
            .unwrap();
        assert_eq!(
            completion_paths(&cwd, "catalog", &rules, &[], true),
            ["source/catalog.md"]
        );
        assert_eq!(
            completion_paths(&cwd, "source/", &rules, &[], true),
            ["source/catalog.md"]
        );
        assert_eq!(
            completion_paths(&cwd, "source/", &rules, &[], false),
            ["source/cache.md", "source/catalog.md"]
        );
    }
}
