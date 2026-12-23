use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use crate::approval_dialog::terminal_reply;
use crate::{background_sessions, managed_sessions, peer_messaging, sessions, tui, worktree};

pub(crate) fn pick_session(
    store: &managed_sessions::Store,
    cwd: &Path,
    rich: bool,
    initial: Option<(String, Vec<(PathBuf, bool)>)>,
    current: Option<(
        &noa_code_agent::SessionJournal,
        Option<&peer_messaging::Session>,
    )>,
) -> io::Result<Option<PathBuf>> {
    use tui::SessionPickerAction;

    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Err(io::Error::other(
            "choose a session from a terminal, or supply an ID or name",
        ));
    }
    let repository = worktree::Repository::open(cwd).ok();
    let has_worktrees = repository
        .as_ref()
        .is_some_and(worktree::Repository::has_linked_worktrees);
    let branch = worktree::current_branch(cwd);
    let mut current_branch_only = false;
    let rich = rich && !tui::screen_reader::enabled();
    let mut all_projects = false;
    let mut all_worktrees = initial.is_some() && repository.is_some();
    let (mut query, named_matches) = initial.unwrap_or_default();
    let mut focused_path = None;
    let current_transcript = current
        .and_then(|(journal, _)| journal.path())
        .and_then(|path| path.canonicalize().ok());
    loop {
        let scope = match (all_projects, all_worktrees) {
            (true, _) => "All projects",
            (false, true) => "Repository worktrees",
            (false, false) => "Current worktree",
        };
        let branch_scope = branch
            .as_ref()
            .filter(|_| current_branch_only)
            .map(|branch| format!("{scope} · Branch: {}", tui::safe_text(branch)));
        let scope = branch_scope.as_deref().unwrap_or(scope);
        let mut paths = store.sessions_for_picker(
            cwd,
            repository.as_ref().filter(|_| all_worktrees),
            all_projects,
        )?;
        for (path, background) in &named_matches {
            if !paths.iter().any(|(entry, _)| entry == path)
                && (all_projects
                    || all_worktrees
                    || noa_code_agent::Session::belongs_to_workspace(path, cwd).unwrap_or(false))
            {
                paths.push((path.clone(), *background));
            }
        }
        let mut candidates = resume_entries(paths);
        if let Some(branch) = branch.as_deref().filter(|_| current_branch_only) {
            candidates.retain(|entry| {
                entry.saved.context.git_branch.as_deref() == Some(branch)
                    && (entry.saved.config.cwd == cwd
                        || repository.as_ref().is_some_and(|repository| {
                            repository.contains_directory(&entry.saved.config.cwd)
                                || entry
                                    .saved
                                    .context
                                    .worktree
                                    .as_ref()
                                    .is_some_and(|worktree| {
                                        repository.contains_directory(&worktree.origin)
                                    })
                        }))
            });
        }
        if !named_matches.is_empty() {
            candidates.sort_by(|a, b| {
                b.modified
                    .cmp(&a.modified)
                    .then_with(|| a.path.cmp(&b.path))
            });
        }
        if !rich
            && let Ok(filter @ background_sessions::links::PullRequestFilter::Url(_)) =
                background_sessions::links::PullRequestFilter::parse(&query)
        {
            let matches = picker_request_matches(&candidates, &filter)?;
            candidates = candidates
                .into_iter()
                .enumerate()
                .filter_map(|(index, entry)| matches.binary_search(&index).is_ok().then_some(entry))
                .collect();
        }
        let show_workspaces = all_projects || all_worktrees || !named_matches.is_empty();
        let action = if rich {
            let now = std::time::SystemTime::now();
            let labels: Vec<_> = candidates
                .iter()
                .map(|entry| {
                    let current = is_current(entry, current_transcript.as_deref());
                    sessions::picker_label(entry, show_workspaces, current, now)
                })
                .collect();
            let selected = focused_path
                .as_ref()
                .and_then(|path| candidates.iter().position(|entry| &entry.path == path))
                .unwrap_or_default();
            let count = match labels.len() {
                0 => String::new(),
                1 => " · 1 session".to_owned(),
                count => format!(" · {count} sessions"),
            };
            tui::select_session_picker_item(
                &format!("Resume a session · {scope}{count}"),
                &labels,
                selected,
                &mut query,
                &tui::SessionPickerScope {
                    has_worktrees,
                    has_branch: branch.is_some(),
                    all_projects,
                    all_worktrees,
                    branch_only: current_branch_only,
                },
                |filter| picker_request_matches(&candidates, filter),
            )?
        } else {
            pick_numbered_session(
                &candidates,
                false,
                show_workspaces,
                Some(NumberedSessionScope {
                    title: scope,
                    has_worktrees,
                    has_branch: branch.is_some(),
                    query: &query,
                }),
            )?
        };
        match action {
            SessionPickerAction::Cancel => return Ok(None),
            SessionPickerAction::Search(text) => query = text,
            SessionPickerAction::ToggleProjects => all_projects = !all_projects,
            SessionPickerAction::ToggleBranch => current_branch_only = !current_branch_only,
            SessionPickerAction::ToggleWorktrees => {
                all_worktrees = all_projects || !all_worktrees;
                all_projects = false;
            }
            SessionPickerAction::Preview(index) => {
                let entry = &candidates[index];
                focused_path = Some(entry.path.clone());
                tui::transcript::Transcript::preview_session(&entry.saved, rich)?;
            }
            SessionPickerAction::Rename(index) => {
                let entry = &candidates[index];
                focused_path = Some(entry.path.clone());
                let Some(name) = tui::read_session_picker_name()? else {
                    continue;
                };
                if name.trim().is_empty() {
                    continue;
                }
                let result = if let Some((journal, peers)) = current
                    && current_transcript.as_ref().is_some_and(|path| {
                        entry
                            .path
                            .canonicalize()
                            .is_ok_and(|candidate| &candidate == path)
                    })
                    && let Some(rename) = journal.name_recorder()
                {
                    rename(&name).map(|()| {
                        if let Some(peers) = peers
                            && let Some(name) = journal.name()
                        {
                            peers.rename(&name);
                        }
                    })
                } else {
                    background_sessions::rename_transcript(&entry.path, &name)
                };
                match result {
                    Ok(()) => query.clear(),
                    Err(error) => eprintln!("Cannot rename session: {error}"),
                }
            }
            SessionPickerAction::Select(index) => {
                let entry = &candidates[index];
                if is_current(entry, current_transcript.as_deref()) {
                    tui::eprint_wrapped(ALREADY_CURRENT);
                    return Ok(None);
                }
                let directory = &entry.saved.config.cwd;
                if all_projects
                    && directory.is_dir()
                    && !noa_code_agent::Session::belongs_to_workspace(&entry.path, cwd)?
                    && !repository
                        .as_ref()
                        .is_some_and(|repo| repo.contains_directory(directory))
                {
                    tui::copy_resume_command(&sessions::resume_command(entry)?)?;
                    return Ok(None);
                }
                return Ok(Some(entry.path.clone()));
            }
        }
    }
}

const ALREADY_CURRENT: &str =
    "Already in this session. Run /resume again to switch to another one.";

fn is_current(entry: &sessions::Entry, current: Option<&Path>) -> bool {
    current.is_some_and(|current| entry.path.canonicalize().is_ok_and(|path| path == current))
}

fn picker_request_matches(
    candidates: &[sessions::Entry],
    filter: &background_sessions::links::PullRequestFilter,
) -> io::Result<Vec<usize>> {
    let linked = background_sessions::pull_request_sessions(filter)?;
    Ok(candidates
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let explicitly_linked = !linked.is_empty()
                && entry
                    .path
                    .canonicalize()
                    .is_ok_and(|path| linked.get(&path).is_some_and(|job| job.linked));
            (explicitly_linked || filter.matches_saved(&entry.saved)).then_some(index)
        })
        .collect())
}

pub(crate) fn resume_entries(paths: Vec<(PathBuf, bool)>) -> Vec<sessions::Entry> {
    paths
        .into_iter()
        .filter_map(|(path, background)| {
            let mut entry = sessions::Entry::read(path)?;
            entry.background = background;
            Some(entry)
        })
        .collect()
}

pub(crate) fn pick_saved_session(
    candidates: &[sessions::Entry],
    rich: bool,
    show_directories: bool,
) -> io::Result<Option<usize>> {
    Ok(
        match pick_numbered_session(candidates, rich, show_directories, None)? {
            tui::SessionPickerAction::Select(index) => Some(index),
            _ => None,
        },
    )
}

struct NumberedSessionScope<'a> {
    title: &'a str,
    has_worktrees: bool,
    has_branch: bool,
    query: &'a str,
}

fn pick_numbered_session(
    candidates: &[sessions::Entry],
    rich: bool,
    show_directories: bool,
    scope: Option<NumberedSessionScope<'_>>,
) -> io::Result<tui::SessionPickerAction> {
    use tui::SessionPickerAction;

    let width = crossterm::terminal::size().map_or(80, |(columns, _)| usize::from(columns));
    let now = std::time::SystemTime::now();
    if let Some(scope) = &scope {
        eprintln!("{}", scope.title);
        let mut switches = vec!["/all to switch projects"];
        if scope.has_worktrees {
            switches.push("/worktrees to switch worktrees");
        }
        if scope.has_branch {
            switches.push("/branch to toggle the current branch");
        }
        eprintln!("{}", switches.join(" · "));
        if candidates.is_empty() {
            eprintln!("No matching sessions.");
        }
        if !candidates.is_empty() {
            eprintln!("/preview NUMBER or /rename NUMBER");
        }
        if scope.query.is_empty() {
            eprintln!("Paste a pull request URL to filter.");
        } else {
            eprintln!(
                "Filter: {} · /search clears the filter",
                tui::safe_text(scope.query)
            );
        }
    }
    for (index, entry) in candidates.iter().enumerate() {
        let id = managed_sessions::id_from_transcript(&entry.path).unwrap_or_default();
        eprintln!("{}", sessions::describe(index + 1, &id, entry, now, width));
        if show_directories {
            eprintln!(
                "   Workspace: {}",
                tui::safe_text(&entry.saved.config.cwd.to_string_lossy())
            );
        }
    }
    let stdin = io::stdin();
    loop {
        eprint!("Choose a session number (Enter cancels): ");
        io::stderr().flush()?;
        let Some(answer) = terminal_reply(&stdin, rich)? else {
            return Ok(SessionPickerAction::Cancel);
        };
        let answer = answer.trim();
        if answer.is_empty() {
            return Ok(SessionPickerAction::Cancel);
        }
        if let Some(scope) = &scope {
            match answer {
                "/all" => return Ok(SessionPickerAction::ToggleProjects),
                "/worktrees" if scope.has_worktrees => {
                    return Ok(SessionPickerAction::ToggleWorktrees);
                }
                "/branch" if scope.has_branch => return Ok(SessionPickerAction::ToggleBranch),
                "/search" if !scope.query.is_empty() => {
                    return Ok(SessionPickerAction::Search(String::new()));
                }
                _ => {}
            }
            if matches!(
                background_sessions::links::PullRequestFilter::parse(answer),
                Ok(background_sessions::links::PullRequestFilter::Url(_))
            ) {
                return Ok(SessionPickerAction::Search(answer.to_owned()));
            }
            if let Some((command, argument)) = answer.split_once(' ')
                && let Some(index) = numbered_session_index(argument, candidates.len())
            {
                match command {
                    "/preview" => return Ok(SessionPickerAction::Preview(index)),
                    "/rename" => return Ok(SessionPickerAction::Rename(index)),
                    _ => {}
                }
            }
        }
        if let Some(index) = numbered_session_index(answer, candidates.len()) {
            return Ok(SessionPickerAction::Select(index));
        }
        if !candidates.is_empty() {
            eprintln!("Enter a number from 1 to {}.", candidates.len());
        }
    }
}

fn numbered_session_index(answer: &str, count: usize) -> Option<usize> {
    answer
        .trim()
        .parse::<usize>()
        .ok()?
        .checked_sub(1)
        .filter(|&index| index < count)
}
