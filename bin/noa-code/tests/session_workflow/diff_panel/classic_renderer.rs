use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::diff_fixtures::worktree_with_diff;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::Value;

#[test]
fn terminal_renderer_diff_panel_cycles_bases_and_remembers_the_repository_choice() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    worktree_with_diff(&workspace);
    workspace.git(&["branch", "-M", "main"]);
    workspace.git(&["switch", "-qc", "feature"]);
    std::fs::write(workspace.path("branch-only.txt"), "committed on feature\n").unwrap();
    workspace.git(&["add", "--", "branch-only.txt"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "Feature",
    ]);
    workspace.git(&["switch", "main"]);
    std::fs::write(workspace.path("main-only.txt"), "committed on main\n").unwrap();
    workspace.git(&["add", "--", "main-only.txt"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "Main advanced",
    ]);
    workspace.git(&["switch", "feature"]);
    let command = || diff_panel_command(&workspace, &state);
    let output = terminal_sequence_with_stdout(
        command(),
        &["--trust-project-instructions", "--model", "sonnet"],
        &[
            ("Enter send", "/diff\r"),
            ("1 file changed before this session", "\x18b"),
            ("+updated diff fixture", "\x18b"),
            ("Branch vs main", "\x1b[1;3B"),
            ("+committed on feature", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Session changes"), "{screen}");
    assert!(screen.contains("Changes against HEAD"), "{screen}");
    assert!(screen.contains("Branch vs main"), "{screen}");
    assert!(!screen.contains("main-only.txt"), "{screen}");
    let checkout = Workspace::new();
    workspace.git(&[
        "worktree",
        "add",
        "--detach",
        checkout.0.to_str().unwrap(),
        "HEAD",
    ]);
    let reopened = terminal_sequence_with_stdout(
        diff_panel_command(&checkout, &state),
        &["--trust-project-instructions", "--model", "sonnet"],
        &[
            ("Enter send", "/diff\r"),
            ("+committed on feature", "/exit\r"),
        ],
        true,
    );
    assert!(reopened.status.success(), "{}", text(&reopened).1);
}

#[test]
fn terminal_renderer_diff_panel_lists_files_and_selects_a_patch() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    worktree_with_diff(&workspace);
    std::fs::write(workspace.path("b new.txt"), "untracked panel fixture\n").unwrap();
    let output = terminal_sequence_with_stdout(
        diff_panel_command(&workspace, &state),
        &["--trust-project-instructions", "--model", "sonnet"],
        &[
            ("Enter send", "/diff\r"),
            ("Session changes", "\x18b"),
            ("+updated diff fixture", "\x1b[1;3B"),
            ("+untracked panel fixture", "/diff\r"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Changes against HEAD"), "{screen}");
    assert!(screen.contains("b new.txt +1 -0"), "{screen}");
    assert!(screen.contains("a tracked.txt +1 -1"), "{screen}");
}

#[test]
fn terminal_renderer_classic_diff_dialog_attaches_the_selected_patch_to_the_model_input() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2046";
    worktree_with_diff(&workspace);
    std::fs::write(workspace.path("b new.txt"), "new file diff\n").unwrap();
    let mut command = diff_panel_command(&workspace, &state);
    command.env("CLAUDE_CODE_NO_FLICKER", "0");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--session-id",
            id,
            "--trust-project-instructions",
            "--model",
            "sonnet",
        ],
        &[
            ("Enter send", "/diff\r"),
            ("Enter open", "\x1b[B\r"),
            ("+new file diff", "\t"),
            ("Enter attach", "\r"),
            ("Enter send", "Explain the diff\r"),
            ("● Failed · workspace-write", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let session = noa_code_agent::Session::read(&path).unwrap();
    let message = session
        .messages
        .iter()
        .find(|message| message.has_user_input())
        .expect("submitted prompt is recorded before connecting to the provider");
    assert!(message.blocks.iter().any(
        |block| matches!(block, noa_code_core::Block::Text(text) if text.ends_with("Explain the diff"))
    ), "{screen}");
    let diff = message
        .blocks
        .iter()
        .find_map(|block| match block {
            noa_code_core::Block::ModelContext(text)
                if text.contains("The user attached this Git diff") =>
            {
                Some(text)
            }
            _ => None,
        })
        .expect("selected diff is part of the model input");
    let diff: Value = serde_json::from_str(diff.lines().last().unwrap()).unwrap();
    assert_eq!(diff["path"], "b new.txt");
    let patch = diff["patch"].as_str().unwrap();
    assert!(patch.contains("\n+new file diff\n"), "{patch}");
    assert!(!patch.contains("updated diff fixture"), "{patch}");
}

#[test]
fn terminal_renderer_diff_panel_can_show_and_hide_tests_and_generated_files() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    worktree_with_diff(&workspace);
    std::fs::write(workspace.path("b.test.ts"), "hidden test sample\n").unwrap();
    std::fs::write(workspace.path("package-lock.json"), "hidden lock sample\n").unwrap();
    let output = terminal_sequence_with_stdout(
        diff_panel_command(&workspace, &state),
        &["--trust-project-instructions", "--model", "sonnet"],
        &[
            ("Enter send", "/diff\r"),
            ("3 files changed before this session", "\x18b"),
            ("2 test or generated files (show)", "\x1b[<0;128;3M"),
            ("2 test or generated files (hide)", "\x1b[1;3B"),
            ("+hidden test sample", "\x1b[<0;128;5M"),
            ("2 test or generated files (show)", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (collapsed, expanded) = screen
        .split_once("2 test or generated files (hide)")
        .unwrap();
    assert!(!collapsed.contains("+hidden test sample"), "{collapsed}");
    let (_, after_selected) = expanded.split_once("+hidden test sample").unwrap();
    let (_, after_collapsed) = after_selected
        .split_once("2 test or generated files (show)")
        .unwrap();
    assert!(
        !after_collapsed.contains("+hidden test sample"),
        "{after_collapsed}"
    );
}
