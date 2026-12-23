use super::copy;
use super::dialog::read_dialog_line;
use super::menu::{MENU_DETAIL, MenuBindings, MenuSearch, select_menu_item_in};
use crate::background_sessions::links::PullRequestFilter;
use std::io::{self, IsTerminal};

pub(crate) enum SessionPickerAction {
    Select(usize),
    Preview(usize),
    Rename(usize),
    ToggleProjects,
    ToggleWorktrees,
    ToggleBranch,
    Search(String),
    Cancel,
}

pub(super) type MatchPullRequest<'a> = dyn FnMut(&PullRequestFilter) -> io::Result<Vec<usize>> + 'a;

pub(super) struct SessionPickerControls {
    pub(super) has_worktrees: bool,
    pub(super) has_branch: bool,
    pub(super) searching: bool,
    pub(super) shortcut: Option<SessionPickerAction>,
}

pub(crate) struct SessionPickerScope {
    pub(crate) has_worktrees: bool,
    pub(crate) has_branch: bool,
    pub(crate) all_projects: bool,
    pub(crate) all_worktrees: bool,
    pub(crate) branch_only: bool,
}

pub(crate) fn session_picker_keys(scope: &SessionPickerScope, has_sessions: bool) -> String {
    let mut keys = Vec::new();
    if has_sessions {
        keys.extend(["Enter resume", "Space preview", "Ctrl+R rename"]);
    }
    keys.push(if scope.all_projects {
        "Ctrl+A this project"
    } else {
        "Ctrl+A all projects"
    });
    if scope.has_worktrees {
        keys.push(if scope.all_worktrees && !scope.all_projects {
            "Ctrl+W this worktree"
        } else {
            "Ctrl+W worktrees"
        });
    }
    if scope.has_branch {
        keys.push(if scope.branch_only {
            "Ctrl+B all branches"
        } else {
            "Ctrl+B current branch"
        });
    }
    keys.push("Esc cancel");
    keys.join(" · ")
}

pub(crate) fn select_session_picker_item(
    title: &str,
    options: &[String],
    selected: usize,
    query: &mut String,
    scope: &SessionPickerScope,
    mut match_pull_request: impl FnMut(&PullRequestFilter) -> io::Result<Vec<usize>>,
) -> io::Result<SessionPickerAction> {
    let mut controls = SessionPickerControls {
        has_worktrees: scope.has_worktrees,
        has_branch: scope.has_branch,
        searching: !query.is_empty(),
        shortcut: None,
    };
    let details = session_picker_keys(scope, !options.is_empty());
    let search = MenuSearch {
        keys: options
            .iter()
            .map(|label| label.replace(MENU_DETAIL, " ").to_lowercase())
            .collect(),
        query,
    };
    let options: Vec<_> = options
        .iter()
        .map(|label| (label.as_str(), false))
        .collect();
    let selected = select_menu_item_in(
        (title, Some(&details)),
        &options,
        false,
        selected,
        MenuBindings::Sessions {
            search,
            controls: &mut controls,
            match_pull_request: &mut match_pull_request,
        },
    )?;
    Ok(controls.shortcut.unwrap_or_else(|| {
        selected.map_or(SessionPickerAction::Cancel, |(index, _)| {
            SessionPickerAction::Select(index)
        })
    }))
}

pub(crate) fn read_session_picker_name() -> io::Result<Option<String>> {
    read_dialog_line("New session name (Enter cancels): ")
}

pub(crate) fn copy_resume_command(command: &str) -> io::Result<()> {
    let destination = if io::stdout().is_terminal() {
        copy::send_to_clipboard(&mut io::stdout().lock(), command)?
    } else {
        copy::send_to_clipboard(&mut io::stderr().lock(), command)?
    };
    eprintln!("Resume command sent to {destination}.");
    Ok(())
}
