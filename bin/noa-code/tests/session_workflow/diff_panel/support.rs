use crate::support::workspace::Workspace;

pub(super) fn diff_fixture_incoming_branch(workspace: &Workspace) {
    workspace.git(&["switch", "-qc", "diff-incoming"]);
    std::fs::write(
        workspace.path("incoming-merge.txt"),
        "incoming merge fixture\n",
    )
    .unwrap();
    workspace.git(&["add", "--", "incoming-merge.txt"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "Incoming",
    ]);
    workspace.git(&["switch", "-"]);
}

pub(super) fn start_diff_fixture_merge(workspace: &Workspace) {
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "merge",
        "--no-commit",
        "--no-ff",
        "diff-incoming",
    ]);
}
