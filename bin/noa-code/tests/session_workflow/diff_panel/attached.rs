use super::support::diff_fixture_incoming_branch;
use super::support::start_diff_fixture_merge;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::diff_fixtures::linked_worktree_with_diff;
use crate::support::diff_fixtures::start_attached_diff_worker;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn attached_terminal_diff_panel_automatically_opens_and_remembers_manual_visibility() {
    let state = Workspace::new();
    let repository = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2044";
    linked_worktree_with_diff(&repository, &workspace);
    let hooks = hook_completing_during_edit(&workspace);
    std::fs::write(workspace.path("editor-opened"), "").unwrap();
    let command = |columns: u16| {
        let mut command = diff_panel_command(&workspace, &state);
        command.env("NOA_TEST_TERMINAL_COLUMNS", columns.to_string());
        command
    };
    start_attached_diff_worker(command(148), id, &hooks);
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let worker = job.join(format!("run-{run}"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !workspace.path("hook-finished").is_file() {
        assert!(
            Instant::now() < deadline,
            "background session did not start"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    std::fs::write(workspace.path("edited.txt"), "new workspace edit\n").unwrap();
    std::fs::write(worker.join("workspace-edited"), "").unwrap();
    let narrow = terminal_sequence_with_stdout(
        command(132),
        &["attach", id],
        &[("noa-code> ", "\x1a")],
        true,
    );
    let screen = text(&narrow).1;
    assert!(narrow.status.success(), "{screen}");
    assert!(!screen.contains("Changes against HEAD"), "{screen}");
    assert!(!screen.contains("Session changes"), "{screen}");
    let wide = terminal_sequence_with_stdout(
        command(148),
        &["attach", id],
        &[
            ("+new workspace edit", "\x1b[<0;147;1Mstill editing"),
            ("noa-code> still editing", "\x1a"),
        ],
        true,
    );
    assert!(wide.status.success(), "{}", text(&wide).1);
    let closed = terminal_sequence_with_stdout(
        command(148),
        &["attach", id],
        &[("noa-code> ", "\x1a")],
        true,
    );
    assert!(closed.status.success(), "{}", text(&closed).1);
    let screen = text(&closed).1;
    assert!(!screen.contains("Changes against HEAD"), "{screen}");
    assert!(!screen.contains("Session changes"), "{screen}");
    let shown = terminal_sequence_with_stdout(
        command(132),
        &["attach", id],
        &[("noa-code> ", "/diff\r"), ("+new workspace edit", "\x1a")],
        true,
    );
    assert!(shown.status.success(), "{}", text(&shown).1);
    let reopened = terminal_sequence_with_stdout(
        command(132),
        &["attach", id],
        &[("+new workspace edit", "\x1a")],
        true,
    );
    let stop = command(148).args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);
    assert!(reopened.status.success(), "{}", text(&reopened).1);
}

#[test]
fn attached_terminal_diff_panel_waits_when_opened_in_a_merge() {
    let state = Workspace::new();
    let repository = Workspace::new();
    let workspace = Arc::new(Workspace::new());
    let id = "286715fb-4698-41e3-89ff-adede1ab2043";
    linked_worktree_with_diff(&repository, &workspace);
    diff_fixture_incoming_branch(&repository);
    start_diff_fixture_merge(&workspace);
    let hooks = hook_completing_during_edit(&workspace);
    std::fs::write(workspace.path("editor-opened"), "").unwrap();
    let command = || diff_panel_command(&workspace, &state);
    start_attached_diff_worker(command(), id, &hooks);
    let checkout = Arc::clone(&workspace);
    let mut step = 0;
    let output = drive_terminal(
        diff_panel_command(&repository, &state),
        &["attach", id],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => (terminal_prompt(screen, "noa-code> ")?, "/diff\r"),
                1 => {
                    let end = terminal_prompt(screen, "Waiting for Git to finish")?;
                    checkout.git(&["merge", "--abort"]);
                    (end, "")
                }
                2 => (
                    terminal_prompt(screen, "+updated diff fixture")?,
                    "/detach\r",
                ),
                _ => return None,
            };
            step += 1;
            Some((end, keys.into()))
        },
    );
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("incoming-merge.txt"), "{screen}");
}

#[test]
fn attached_terminal_diff_panel_refreshes_the_workers_checkout_and_keeps_the_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let launch_directory = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2041";
    linked_worktree_with_diff(&launch_directory, &workspace);
    std::fs::write(
        launch_directory.path("a tracked.txt"),
        "attacher checkout fixture\n",
    )
    .unwrap();
    std::fs::write(workspace.path("b new.txt"), "worker untracked patch\n").unwrap();
    let settings = hook_completing_during_edit(&workspace);
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Chat","bindings":{"f8":"command:diff"}},{"context":"DiffPanel","bindings":{"f7":"app:cycleDiffBase"}}]}"#,
    )
    .unwrap();
    let worker = || diff_panel_command(&workspace, &state);
    start_attached_diff_worker(worker(), id, &settings);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let tracked = workspace.path("a tracked.txt");
    let mut steps = VecDeque::from([
        ("noa-code> ", "draft stays here\x1b[19~"),
        ("Session changes", "\x1b[18~"),
        ("+updated diff fixture", "\x1b[1;3B"),
        ("+worker untracked patch", "\x1b[1;3A"),
        ("+updated diff fixture", ""),
        ("+new worker patch", "\x1b[19~"),
        ("noa-code> draft stays here", ""),
        ("The worker completed its hook.", "\x1a"),
    ]);
    let output = drive_terminal(
        diff_panel_command(&launch_directory, &state),
        &["attach", id],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let mut end = terminal_prompt(screen, marker)?;
            if marker == "The worker completed its hook." {
                end += terminal_prompt(&screen[end..], "noa-code> draft stays here")?;
            }
            if marker == "+updated diff fixture" && keys.is_empty() {
                std::fs::write(&tracked, "new worker patch\n").unwrap();
            }
            if marker == "noa-code> draft stays here" && keys.is_empty() {
                assert!(!finished.exists());
                std::fs::write(&release, "").unwrap();
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let stop = worker().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Changes against HEAD"), "{screen}");
    assert!(!screen.contains("attacher checkout fixture"), "{screen}");
    assert!(!screen.contains("Message queued."), "{screen}");
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let log = std::fs::read_to_string(job.join(format!("run-{run}/output"))).unwrap();
    assert!(!log.contains("new worker patch"), "{log}");
}

#[test]
fn attached_terminal_diff_panel_attaches_only_the_last_selected_patch_to_one_prompt() {
    let state = Workspace::new();
    let repository = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2045";
    linked_worktree_with_diff(&repository, &workspace);
    std::fs::write(workspace.path("b new.txt"), "new file diff\n").unwrap();
    let settings = hook_completing_during_edit(&workspace);
    let command = || diff_panel_command(&workspace, &state);
    start_attached_diff_worker(command(), id, &settings);
    let output = terminal_sequence_with_stdout(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "/diff\r"),
            ("Session changes", "\x18b"),
            ("+updated diff fixture", "\x1b[<0;128;5M"),
            ("Diff attached", "\x1b[1;3B"),
            ("+new file diff", "\x1b[<0;128;5M"),
            ("Diff attached", "/diff\r"),
            ("noa-code> ", "Explain the diff\r"),
            ("Message queued.", "Next question\r"),
            ("Message queued.", "/detach\r"),
        ],
        true,
    );
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let input = std::fs::read_to_string(job.join(format!("run-{run}/input"))).unwrap();
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let frames = input
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|frame| frame["type"] == "user")
        .collect::<Vec<_>>();
    assert_eq!(frames.len(), 3, "{screen}");
    assert_eq!(frames[0]["message"]["content"], "Hold for attached diff");
    assert_eq!(frames[1]["message"]["content"], "Explain the diff");
    assert_eq!(frames[1]["noa_diff"]["path"], "b new.txt");
    let patch = frames[1]["noa_diff"]["patch"].as_str().unwrap();
    assert!(patch.contains("\n+new file diff\n"), "{patch}");
    assert!(!patch.contains("updated diff fixture"), "{patch}");
    assert_eq!(frames[2]["message"]["content"], "Next question");
    assert!(frames[2].get("noa_diff").is_none());
}

#[test]
fn attached_terminal_diff_panel_enforces_the_worker_read_rules() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let launch_directory = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2042";
    linked_worktree_with_diff(&launch_directory, &workspace);
    let mut settings: Value =
        serde_json::from_str(&hook_completing_during_edit(&workspace)).unwrap();
    settings["permissions"]["deny"] = json!(["Read(./a tracked.txt)"]);
    std::fs::write(workspace.path("editor-opened"), "").unwrap();
    let command = || diff_panel_command(&workspace, &state);
    start_attached_diff_worker(command(), id, &settings.to_string());
    let output = terminal_sequence_with_stdout(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "/diff\r"),
            ("Diff unavailable with the active file-read", "/detach\r"),
        ],
        true,
    );
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("updated diff fixture"), "{screen}");
}
