use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use std::process::Command;

pub(crate) fn start_attached_diff_worker(mut command: Command, id: &str, settings: &str) {
    let started = command
        .args([
            "--bg",
            "--session-id",
            id,
            "--model",
            "sonnet",
            "--trust-project-instructions",
            "--settings",
            settings,
            "Hold for attached diff",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
}

pub(crate) fn linked_worktree_with_diff(repository: &Workspace, checkout: &Workspace) {
    worktree_with_diff(repository);
    repository.git(&[
        "worktree",
        "add",
        "--detach",
        checkout.0.to_str().unwrap(),
        "HEAD",
    ]);
    std::fs::write(checkout.path("a tracked.txt"), "updated diff fixture\n").unwrap();
}

pub(crate) fn worktree_with_diff(workspace: &Workspace) {
    workspace.init_git();
    std::fs::write(workspace.path("a tracked.txt"), "original diff fixture\n").unwrap();
    workspace.git(&["add", "--", "a tracked.txt"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "Initial",
    ]);
    std::fs::write(workspace.path("a tracked.txt"), "updated diff fixture\n").unwrap();
}

pub(crate) fn diff_panel_command(workspace: &Workspace, state: &Workspace) -> Command {
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env("NOA_TEST_TERMINAL_COLUMNS", "132")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    command
}
