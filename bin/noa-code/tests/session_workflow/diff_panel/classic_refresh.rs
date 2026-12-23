use super::support::diff_fixture_incoming_branch;
use super::support::start_diff_fixture_merge;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::diff_fixtures::worktree_with_diff;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use std::collections::VecDeque;

#[test]
fn terminal_renderer_diff_panel_obeys_file_read_restrictions() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    worktree_with_diff(&workspace);
    let mut opened = false;
    let output = drive_terminal(
        diff_panel_command(&workspace, &state),
        &[
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            r#"{"permissions":{"deny":["Read(./a tracked.txt)"]}}"#,
        ],
        true,
        move |screen| {
            if !opened {
                let end = terminal_prompt(screen, "Enter send")?;
                opened = true;
                return Some((end, "/diff\r".into()));
            }
            let notice = terminal_prompt(
                screen,
                "Diff unavailable with the active file-read permissions.",
            )?;
            let ready = terminal_prompt(&screen[notice..], "Enter send")?;
            Some((notice + ready, "/exit\r".into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("updated diff fixture"), "{screen}");
}

#[test]
fn terminal_renderer_diff_panel_refreshes_without_interrupting_work() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    worktree_with_diff(&workspace);
    let settings = hook_completing_during_edit(&workspace);
    let tracked = workspace.path("a tracked.txt");
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    workspace.git(&[
        "config",
        "filter.fixture.clean",
        "touch unexpected-filter; cat",
    ]);
    std::fs::write(workspace.path(".gitattributes"), "*.txt filter=fixture\n").unwrap();
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Chat","bindings":{"f8":"command:diff"}}]}"#,
    )
    .unwrap();
    let mut steps = VecDeque::from([
        ("Working · /btw", "draft for later\x1b[19~"),
        ("Session changes", "\x18b"),
        ("+updated diff fixture", ""),
        ("+second version from live refresh", "\x1b[19~"),
        ("› draft for later", ""),
        ("The worker completed its hook.", ""),
        ("› draft for later", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        diff_panel_command(&workspace, &state),
        &[
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &settings,
            "Hold for diff refresh",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            match marker {
                "+updated diff fixture" => {
                    std::fs::write(&tracked, "second version from live refresh\n").unwrap();
                }
                "› draft for later" if keys.is_empty() => {
                    assert!(!finished.exists());
                    std::fs::write(&release, "").unwrap();
                }
                _ => (),
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Changes against HEAD"), "{screen}");
    assert!(!screen.contains("Queued: /diff"), "{screen}");
    assert!(!workspace.path("unexpected-filter").exists(), "{screen}");
}

#[test]
fn terminal_renderer_diff_panel_freezes_an_open_patch_during_merge() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    worktree_with_diff(&workspace);
    diff_fixture_incoming_branch(&workspace);
    let command = diff_panel_command(&workspace, &state);
    let mut step = 0;
    let output = drive_terminal(
        command,
        &["--trust-project-instructions", "--model", "sonnet"],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => (terminal_prompt(screen, "Enter send")?, "/diff\r"),
                1 => (terminal_prompt(screen, "Session changes")?, "\x18b"),
                2 => {
                    let end = terminal_prompt(screen, "+updated diff fixture")?;
                    start_diff_fixture_merge(&workspace);
                    (end, "")
                }
                3 => {
                    let end = terminal_prompt(screen, "Changes against HEAD · paused")?;
                    let previous = terminal_prompt(&screen[end..], "+updated diff fixture")?;
                    workspace.git(&["merge", "--abort"]);
                    std::fs::write(
                        workspace.path("a tracked.txt"),
                        "diff resumed after merge\n",
                    )
                    .unwrap();
                    (end + previous, "")
                }
                4 => (
                    terminal_prompt(screen, "+diff resumed after merge")?,
                    "/exit\r",
                ),
                _ => return None,
            };
            step += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("incoming-merge.txt"), "{screen}");
}
