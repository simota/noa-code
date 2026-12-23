use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

#[test]
fn a_new_worktree_copies_only_gitignored_files_selected_from_the_main_checkout() {
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::write(
        workspace.path(".gitignore"),
        "*.local\nvendor/\noptional/\n.claude/\n",
    )
    .unwrap();
    std::fs::write(workspace.path("tracked.local"), "committed").unwrap();
    workspace.git(&["add", "-f", ".gitignore", "tracked.local"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "initial",
    ]);
    for (file, content) in [
        ("config.local", "fixture preference"),
        ("ignored.local", "excluded"),
        ("tracked.local", "changed in main"),
        ("loose.txt", "untracked but not ignored"),
        ("vendor/tool/config.json", "vendor configuration"),
        ("optional/config.json", "undiscovered ignored directory"),
        (".claude/skills/fixture.md", "local skill"),
        (
            ".claude/worktrees/unregistered/other.local",
            "unrelated checkout",
        ),
    ] {
        let path = workspace.path(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    std::fs::set_permissions(
        workspace.path("config.local"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    std::os::unix::fs::symlink(workspace.path("loose.txt"), workspace.path("linked.local"))
        .unwrap();
    std::fs::write(
        workspace.path(".worktreeinclude"),
        "# Local development files\n*.local\n!ignored.local\nloose.txt\n**/config.json\nvendor/**/config.json\n**/.claude/skills/*.md\n",
    )
    .unwrap();
    let launch = |cwd: &Path, name| {
        let output = noa_code(
            None,
            &["-p", "--cwd", cwd.to_str().unwrap(), "-w", name, "/context"],
            "",
        );
        assert!(output.status.success(), "{}", text(&output).1);
    };
    launch(&workspace.path("vendor"), "included");
    let first = workspace.path(".claude/worktrees/included");
    for (file, content) in [
        ("config.local", "fixture preference"),
        ("tracked.local", "committed"),
        ("vendor/tool/config.json", "vendor configuration"),
        (".claude/skills/fixture.md", "local skill"),
    ] {
        assert_eq!(std::fs::read_to_string(first.join(file)).unwrap(), content);
    }
    assert_eq!(
        std::fs::metadata(first.join("config.local"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    for file in [
        "ignored.local",
        "loose.txt",
        "linked.local",
        "optional/config.json",
        ".claude/worktrees",
    ] {
        assert!(first.join(file).symlink_metadata().is_err(), "{file}");
    }
    std::fs::write(first.join("config.local"), "edited in worktree").unwrap();
    launch(&workspace.0, "included");
    assert_eq!(
        std::fs::read_to_string(first.join("config.local")).unwrap(),
        "edited in worktree"
    );
    launch(&first, "from-linked");
    assert_eq!(
        std::fs::read_to_string(workspace.path(".claude/worktrees/from-linked/config.local"))
            .unwrap(),
        "fixture preference"
    );
}

#[test]
fn worktree_includes_preserve_existing_checkout_paths() {
    let workspace = Workspace::new();
    let outside = Workspace::new();
    workspace.init_git();
    let commit = || {
        workspace.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ])
    };
    std::fs::write(workspace.path(".gitignore"), "local/\n*.local\n").unwrap();
    std::fs::write(workspace.path("kept.local"), "tracked at cached base").unwrap();
    std::os::unix::fs::symlink(&outside.0, workspace.path("local")).unwrap();
    workspace.git(&["add", "-f", ".gitignore", "kept.local", "local"]);
    commit();
    workspace.git(&["update-ref", "refs/remotes/origin/HEAD", "HEAD"]);
    workspace.git(&["rm", "-q", "kept.local", "local"]);
    commit();
    std::fs::create_dir(workspace.path("local")).unwrap();
    std::fs::write(workspace.path("local/file"), "local only").unwrap();
    std::fs::write(workspace.path("kept.local"), "main only").unwrap();
    std::fs::write(workspace.path("new.local"), "selected").unwrap();
    std::fs::write(workspace.path(".worktreeinclude"), "*.local\nlocal/\n").unwrap();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "-w",
            "preserved",
            "/context",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let worktree = workspace.path(".claude/worktrees/preserved");
    assert_eq!(
        std::fs::read_to_string(worktree.join("new.local")).unwrap(),
        "selected"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("kept.local")).unwrap(),
        "tracked at cached base"
    );
    assert!(!outside.path("file").exists());
}

#[test]
fn creating_a_worktree_does_not_run_checkout_hooks_or_repository_filters() {
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::write(
        workspace.path(".gitattributes"),
        "tracked.txt filter=fixture\n",
    )
    .unwrap();
    std::fs::write(workspace.path("tracked.txt"), "committed").unwrap();
    workspace.git(&["add", ".gitattributes", "tracked.txt"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "initial",
    ]);
    let hook = workspace.path(".git/hooks/post-checkout");
    noa_code_tools::subprocess::write_executable(&hook, "#!/bin/sh\nprintf hook > hook-ran\n")
        .unwrap();
    workspace.git(&["config", "filter.fixture.smudge", "cat; printf '.filtered'"]);
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "-w",
            "isolation",
            "/context",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let worktree = workspace.path(".claude/worktrees/isolation");
    assert!(!worktree.join("hook-ran").exists());
    assert_eq!(
        std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
        "committed"
    );
}

#[test]
fn worktree_base_ref_uses_cached_origin_head_unless_head_is_selected() {
    let workspace = Workspace::new();
    workspace.init_git();
    let commit = || {
        workspace.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ])
    };
    std::fs::write(workspace.path("tracked.txt"), "cached default").unwrap();
    workspace.git(&["add", "tracked.txt"]);
    commit();
    workspace.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    workspace.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
    ]);
    std::fs::write(workspace.path("tracked.txt"), "local head").unwrap();
    workspace.git(&["add", "tracked.txt"]);
    commit();
    for (name, options, expected) in [
        ("fresh", "{}", "cached default"),
        ("local", r#"{"worktree":{"baseRef":"head"}}"#, "local head"),
    ] {
        let output = noa_code(
            None,
            &[
                "-p",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "-w",
                name,
                "--settings",
                options,
                "/context",
            ],
            "",
        );
        assert!(output.status.success(), "{}", text(&output).1);
        assert_eq!(
            std::fs::read_to_string(
                workspace.path(&format!(".claude/worktrees/{name}/tracked.txt"))
            )
            .unwrap(),
            expected
        );
    }
}

#[test]
fn worktree_fresh_fetches_the_remote_default_after_the_cached_fetch_ages() {
    let workspace = Workspace::new();
    let origin = Workspace::new();
    origin.git(&["init", "-qb", "trunk"]);
    let commit = |repo: &Workspace, contents| {
        std::fs::write(repo.path("tracked.txt"), contents).unwrap();
        repo.git(&["add", "tracked.txt"]);
        repo.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            contents,
        ]);
    };
    commit(&origin, "cached");
    workspace.git(&["clone", "-q", origin.0.to_str().unwrap(), "."]);
    workspace.git(&["fetch", "-q", "origin"]);
    commit(&workspace, "local head");
    commit(&origin, "origin advance");

    let enter = |name, settings, expected| {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .args([
                "-p",
                "--no-session-persistence",
                "--worktree",
                name,
                "--settings",
                settings,
                "/context",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{name}: {}", text(&output).1);
        let file = workspace.path(&format!(".claude/worktrees/{name}/tracked.txt"));
        assert_eq!(std::fs::read_to_string(file).unwrap(), expected);
    };
    let age_fetch = || {
        std::fs::File::open(workspace.path(".git/FETCH_HEAD"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(25 * 60 * 60))
            .unwrap();
    };
    enter("recent", "{}", "cached");
    age_fetch();
    enter(
        "head-only",
        r#"{"worktree":{"baseRef":"head"}}"#,
        "local head",
    );
    assert!(
        workspace
            .path(".git/FETCH_HEAD")
            .metadata()
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap()
            > Duration::from_secs(24 * 60 * 60)
    );
    enter("refresh", "{}", "origin advance");

    origin.git(&["checkout", "-qb", "new-default"]);
    commit(&origin, "new default");
    age_fetch();
    enter("renamed-default", "{}", "new default");
    workspace.git(&[
        "remote",
        "set-url",
        "origin",
        origin.path("missing").to_str().unwrap(),
    ]);
    age_fetch();
    enter("fallback", "{}", "new default");
    assert_eq!(
        std::fs::read_to_string(workspace.path("tracked.txt")).unwrap(),
        "local head"
    );
}

#[test]
fn worktree_can_fetch_a_pull_or_merge_request_head_from_origin() {
    let workspace = Workspace::new();
    let origin = Workspace::new();
    for repo in [&workspace, &origin] {
        repo.init_git();
        repo.git(&["config", "user.name", "Fixture"]);
        repo.git(&["config", "user.email", "fixture@example.invalid"]);
    }
    let commit = |repo: &Workspace, content| {
        std::fs::write(repo.path("tracked.txt"), content).unwrap();
        repo.git(&["add", "tracked.txt"]);
        repo.git(&["commit", "-qm", content]);
    };
    commit(&workspace, "local head");
    commit(&origin, "pull request head");
    origin.git(&["update-ref", "refs/pull/41/head", "HEAD"]);
    origin.git(&["update-ref", "refs/pull/42/head", "HEAD"]);
    origin.git(&["update-ref", "refs/pull/44/head", "HEAD"]);
    commit(&origin, "merge request head");
    origin.git(&["update-ref", "refs/merge-requests/43/head", "HEAD"]);
    origin.git(&["update-ref", "refs/merge-requests/44/head", "HEAD"]);
    workspace.git(&["remote", "add", "origin", origin.0.to_str().unwrap()]);

    let enter = |request: &str| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .args([
                "-p",
                "--no-session-persistence",
                "--worktree",
                request,
                "/context",
            ])
            .output()
            .unwrap()
    };
    for (request, directory, expected) in [
        ("#41", "pr-41", "pull request head"),
        (
            "https://github.com/another/repository/pull/42",
            "pr-42",
            "pull request head",
        ),
        (
            "https://gitlab.example/group/subgroup/repository/-/merge_requests/43",
            "pr-43",
            "merge request head",
        ),
    ] {
        let output = enter(request);
        assert!(output.status.success(), "{request}: {}", text(&output).1);
        let file = workspace.path(&format!(".claude/worktrees/{directory}/tracked.txt"));
        assert_eq!(std::fs::read_to_string(file).unwrap(), expected);
    }

    let conflict = enter("#44");
    assert!(!conflict.status.success());
    assert!(text(&conflict).1.contains("both refs at different commits"));
    let missing = enter("#45");
    assert!(!missing.status.success());
    assert!(text(&missing).1.contains("Failed to fetch PR/MR #45"));
    for directory in ["pr-44", "pr-45"] {
        assert!(
            !workspace
                .path(&format!(".claude/worktrees/{directory}"))
                .exists()
        );
    }
    assert!(!workspace.path(".git/FETCH_HEAD").exists());
    let temporary_refs = Command::new("git")
        .current_dir(&workspace.0)
        .args(["for-each-ref", "refs/noa-code/worktree-fetch/"])
        .output()
        .unwrap();
    assert!(temporary_refs.stdout.is_empty());
    assert_eq!(
        std::fs::read_to_string(workspace.path("tracked.txt")).unwrap(),
        "local head"
    );

    workspace.git(&["remote", "remove", "origin"]);
    let reopened = enter("#41");
    assert!(reopened.status.success(), "{}", text(&reopened).1);
}

#[test]
fn a_worktree_refuses_a_symlinked_workspace_directory() {
    let workspace = Workspace::new();
    workspace.init_git();
    let outside = Workspace::new();
    std::os::unix::fs::symlink(&outside.0, workspace.path(".claude")).unwrap();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "-w",
            "refused",
            "/context",
        ],
        "",
    );
    assert!(!output.status.success());
    assert!(
        text(&output)
            .1
            .contains("must be a directory without symlinks")
    );
    assert!(!outside.path("worktrees").exists());
}
