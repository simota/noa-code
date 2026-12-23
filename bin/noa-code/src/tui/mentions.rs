use super::editor::Editor;
use super::prompt_keys::PromptMode;
use super::{emoji, terminal_options};
use crate::background_tasks;
use crossterm::event::{KeyCode, KeyEvent};
use noa_code_tools::PermissionRules;
use std::path::{Path, PathBuf};

pub(super) fn mention_query(draft: &str) -> Option<(&str, &str)> {
    let prefix = draft.trim_end_matches(|ch: char| !ch.is_whitespace());
    draft[prefix.len()..]
        .strip_prefix('@')
        .map(|query| (prefix, query))
}

pub(super) fn matching_resource_mentions(
    editor: &Editor,
    mode: PromptMode,
    resources: &[String],
) -> Vec<String> {
    if resources.is_empty()
        || mode == PromptMode::Reply
        || !editor.at_end()
        || editor.text().first() == Some(&'!')
    {
        return Vec::new();
    }
    let draft: String = editor.text().iter().collect();
    let Some((prefix, query)) = mention_query(&draft) else {
        return Vec::new();
    };
    let query = query.to_ascii_lowercase();
    let mut matched = resources
        .iter()
        .filter_map(|mention| {
            let candidate = mention[1..].to_ascii_lowercase();
            let starts_with = candidate.starts_with(&query);
            let mut chars = candidate.chars();
            (starts_with
                || query
                    .chars()
                    .all(|ch| chars.any(|candidate| ch == candidate)))
            .then_some((!starts_with, mention))
        })
        .collect::<Vec<_>>();
    matched.sort_unstable();
    matched
        .into_iter()
        .take(8)
        .map(|(_, mention)| format!("{prefix}{mention}"))
        .collect()
}

pub(super) fn directory_completions(cwd: &Path, partial: &str) -> Vec<String> {
    let (prefix, name) = partial
        .rfind(std::path::MAIN_SEPARATOR)
        .map_or(("", partial), |separator| partial.split_at(separator + 1));
    let Ok(parent) = PermissionRules::directory_target(cwd, Path::new(prefix)) else {
        return Vec::new();
    };
    let Ok(entries) = parent.read_dir() else {
        return Vec::new();
    };
    let mut matches = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let candidate = entry.file_name().into_string().ok()?;
            (candidate.starts_with(name)
                && (!candidate.starts_with('.') || name.starts_with('.'))
                && !candidate.chars().any(char::is_control)
                && entry.path().is_dir())
            .then(|| format!("{prefix}{candidate}"))
        })
        .collect::<Vec<_>>();
    matches.sort_unstable();
    matches.truncate(8);
    matches
}

#[derive(Clone, Copy)]
pub(super) struct EditorWorkspace<'a> {
    pub(super) cwd: &'a Path,
    pub(super) ide: Option<&'a crate::ide::Session>,
    pub(super) permissions: Option<&'a PermissionRules>,
    pub(super) launch_roots: &'a [(PathBuf, PathBuf)],
    pub(super) respect_gitignore: bool,
    pub(super) external_editor_reference: Option<&'a str>,
    pub(super) file_suggestion: Option<&'a crate::file_suggestion::FileSuggestion>,
}

pub(super) fn matching_file_mentions(
    editor: &Editor,
    mode: PromptMode,
    workspace: EditorWorkspace<'_>,
) -> Vec<String> {
    if mode == PromptMode::Reply || !editor.at_end() || editor.text().first() == Some(&'!') {
        return Vec::new();
    }
    let Some(permissions) = workspace.permissions else {
        return Vec::new();
    };
    let draft: String = editor.text().iter().collect();
    let Some((prefix, query)) = noa_code_tools::file_mentions::completion_query(&draft) else {
        return Vec::new();
    };
    if let Some(paths) = workspace
        .file_suggestion
        .and_then(|command| command.suggest_now(workspace.cwd, &query))
    {
        return paths
            .into_iter()
            .map(|path| {
                format!(
                    "{prefix}{}",
                    noa_code_tools::file_mentions::format_completion(&path)
                )
            })
            .collect();
    }
    noa_code_tools::file_mentions::completion_paths(
        workspace.cwd,
        &query,
        permissions,
        workspace.launch_roots,
        workspace.respect_gitignore,
    )
    .into_iter()
    .map(|path| {
        format!(
            "{prefix}{}",
            noa_code_tools::file_mentions::format_completion(&path)
        )
    })
    .collect()
}

pub(super) fn matching_emoji(editor: &Editor, mode: PromptMode) -> Vec<String> {
    if mode == PromptMode::Reply
        || !editor.at_end()
        || !terminal_options::options().emoji_completion
    {
        return Vec::new();
    }
    emoji::suggestions(&editor.text().iter().collect::<String>())
}

pub(super) fn matching_teammate_mentions(
    editor: &Editor,
    tasks: &background_tasks::Tasks,
) -> Vec<String> {
    if !editor.at_end() {
        return Vec::new();
    }
    let draft: String = editor.text().iter().collect();
    let address = draft.trim_start();
    let Some(name) = address
        .strip_prefix('@')
        .filter(|name| !name.contains(char::is_whitespace))
    else {
        return Vec::new();
    };
    let prefix = &draft[..draft.len() - address.len()];
    tasks
        .teammates()
        .iter()
        .map(background_tasks::Job::teammate_name)
        .filter(|candidate| candidate.starts_with(name))
        .take(8)
        .map(|candidate| format!("{prefix}@{candidate} "))
        .collect()
}

pub(super) fn matching_mentions(
    editor: &Editor,
    mode: PromptMode,
    workspace: Option<EditorWorkspace<'_>>,
    teammates: Option<&background_tasks::Tasks>,
    peers: Option<&crate::peer_messaging::Session>,
    resources: &[String],
) -> (Vec<String>, usize) {
    let resources = matching_resource_mentions(editor, mode, resources);
    let mut local = teammates
        .filter(|_| mode != PromptMode::Reply)
        .map_or_else(Vec::new, |tasks| matching_teammate_mentions(editor, tasks));
    if let Some(peers) = peers
        && mode != PromptMode::Reply
        && editor.at_end()
        && editor.text().first() != Some(&'!')
        && editor.text().contains(&'@')
    {
        let draft: String = editor.text().iter().collect();
        if let Some((prefix, query)) = noa_code_tools::file_mentions::completion_query(&draft) {
            let matches = peers
                .mention_completions(&query, |name| local.contains(&format!("{prefix}@{name} ")));
            local.extend(matches.into_iter().map(|token| format!("{prefix}{token}")));
        }
    }
    let limit = if workspace.is_some_and(|workspace| workspace.file_suggestion.is_some()) {
        15
    } else {
        8
    };
    if let Some(workspace) = workspace {
        let mut files = matching_file_mentions(editor, mode, workspace);
        files.retain(|file| !local.contains(file));
        local.extend(files);
    }
    local.truncate(limit - resources.len().min(2));
    let local_count = local.len();
    local.extend(
        resources
            .into_iter()
            .take(limit.saturating_sub(local_count)),
    );
    (local, local_count)
}

pub(super) fn complete_file_mention(
    editor: &mut Editor,
    key: KeyEvent,
    matches: &[String],
    selected: bool,
) -> bool {
    if !key.modifiers.is_empty() {
        return false;
    }
    if key.code == KeyCode::Enter && !selected {
        let draft: String = editor.text().iter().collect();
        if noa_code_tools::file_mentions::completion_query(&draft)
            .is_none_or(|(_, query)| query.is_empty() || query.ends_with('/'))
        {
            return false;
        }
    }
    if matches!(key.code, KeyCode::Tab | KeyCode::Enter)
        && let Some(path) = matches.first()
    {
        editor.replace_text(path);
        return true;
    }
    false
}

#[cfg(test)]
pub(crate) fn draft_with_ide_mentions(
    ide: &crate::ide::Session,
    cwd: &Path,
    draft: &str,
) -> String {
    let mut editor = Editor::default();
    editor.insert(draft);
    editor.insert_ide_mentions(ide, cwd);
    editor.take()
}
