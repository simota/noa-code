use crate::review::comparison::View;

use super::{FileDiff, Files, PatchLine, PendingView};
use crate::tui::safe_text;

pub(super) fn test_or_generated(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let (dirs, name) = path.rsplit_once('/').unwrap_or(("", &path));
    dirs.split('/').any(|dir| {
        matches!(
            dir,
            "test"
                | "tests"
                | "spec"
                | "specs"
                | "fixtures"
                | "__fixtures__"
                | "__tests__"
                | "__mocks__"
                | "__snapshots__"
                | "node_modules"
                | "dist"
                | "build"
                | "coverage"
                | "vendor"
        )
    }) || matches!(
        name,
        "package-lock.json" | "npm-shrinkwrap.json" | "bun.lockb" | "pnpm-lock.yaml"
    ) || [".lock", ".snap", ".d.ts", ".pb.go", ".pb.ts"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
        || [
            ".test.",
            ".spec.",
            "_test.",
            ".generated.",
            ".gen.",
            ".min.",
        ]
        .iter()
        .any(|marker| name.contains(marker))
}

pub(super) fn parse_view(view: View) -> PendingView {
    (
        view.turns,
        view.snapshot
            .transpose()
            .map(|snapshot| snapshot.map(Files::from)),
    )
}

pub(super) fn parse(diff: &str) -> Vec<FileDiff> {
    let highlighting = crate::tui::terminal_options::options().diff_highlighting;
    let mut files = Vec::new();
    let mut current: Option<FileDiff> = None;
    let mut in_hunk = false;
    for raw in diff.split_inclusive('\n') {
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(paths) = line.strip_prefix("diff --git ") {
            files.extend(current.take().map(FileDiff::with_highlights));
            let path = header_path(paths);
            current = Some(FileDiff {
                path: safe_text(path),
                patch: raw.to_owned(),
                ..FileDiff::default()
            });
            in_hunk = false;
        } else if let Some(file) = &mut current {
            file.patch.push_str(raw);
            in_hunk |= line.starts_with("@@");
            if in_hunk {
                file.added += usize::from(line.starts_with('+'));
                file.removed += usize::from(line.starts_with('-'));
            } else if let Some(path) = line
                .strip_prefix("rename to ")
                .or_else(|| line.strip_prefix("+++ b/"))
                .or_else(|| line.strip_prefix("--- a/"))
                .or_else(|| {
                    line.strip_prefix("+++ \"b/")
                        .and_then(|path| path.strip_suffix('\"'))
                })
                .or_else(|| {
                    line.strip_prefix("--- \"a/")
                        .and_then(|path| path.strip_suffix('\"'))
                })
            {
                file.path = safe_text(path.trim_end_matches('\t'));
            }
            file.lines.push(
                PatchLine::new(safe_text(line).replace('\t', "    "), in_hunk)
                    .with_grammar(&file.path, highlighting),
            );
        }
    }
    files.extend(current.map(FileDiff::with_highlights));
    files
}

pub(super) fn header_path(paths: &str) -> &str {
    if let Some(quoted) = paths.strip_prefix("\"a/") {
        return quoted.split_once("\" \"b/").map_or(paths, |(path, _)| path);
    }
    paths
        .strip_prefix("a/")
        .and_then(|paths| {
            paths.match_indices(" b/").find_map(|(index, _)| {
                let path = &paths[index + 3..];
                (&paths[..index] == path).then_some(path)
            })
        })
        .unwrap_or(paths)
}
