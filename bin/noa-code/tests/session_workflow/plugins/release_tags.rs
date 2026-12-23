use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use std::process::Command;

#[test]
fn plugin_tag_previews_creates_and_pushes_only_the_requested_release() {
    let workspace = Workspace::new();
    workspace.init_git();
    workspace.git(&["config", "user.name", "Fixture"]);
    workspace.git(&["config", "user.email", "fixture@example.invalid"]);
    workspace.git(&["config", "tag.gpgsign", "false"]);
    let plugin = workspace.path("plugins/release fixture/.claude-plugin");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(
        plugin.join("plugin.json"),
        r#"{"name":"local-formatter","description":"A local fixture","author":{"name":"Fixture"}}"#,
    )
    .unwrap();
    std::fs::create_dir(workspace.path(".claude-plugin")).unwrap();
    std::fs::write(
        workspace.path(".claude-plugin/marketplace.json"),
        r#"{"name":"fixtures","owner":{"name":"Fixture"},"plugins":[{"name":"alias","source":"./plugins/release fixture","version":"1.2.3-beta.1"}]}"#,
    )
    .unwrap();
    workspace.git(&["add", "."]);
    workspace.git(&["-c", "commit.gpgsign=false", "commit", "-qm", "Fixture"]);
    std::fs::write(workspace.path("unrelated.txt"), "unrelated work").unwrap();
    let remote = Workspace::new();
    remote.git(&["init", "--bare", "-q"]);
    workspace.git(&["remote", "add", "mirror", remote.0.to_str().unwrap()]);
    let run = |arguments: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .args(["plugin", "tag", "plugins/release fixture"])
            .args(arguments)
            .output()
            .unwrap()
    };
    let tag = "local-formatter--v1.2.3-beta.1";
    let reference = format!("refs/tags/{tag}");
    let list = |repo: &Workspace| {
        let output = Command::new("git")
            .current_dir(&repo.0)
            .args([
                "for-each-ref",
                "--format=%(objecttype) %(contents:subject)",
                &reference,
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let dry_run = run(&["--dry-run", "--push", "--remote", "mirror"]);
    assert!(dry_run.status.success(), "{:?}", text(&dry_run));
    let (stdout, _) = text(&dry_run);
    assert!(
        stdout.contains("1.2.3-beta.1 (from marketplace entry)"),
        "{stdout}"
    );
    assert!(stdout.contains("Dry run"), "{stdout}");
    assert!(list(&workspace).is_empty());
    assert!(list(&remote).is_empty());
    let created = run(&[
        "--push",
        "--remote",
        "mirror",
        "-m",
        "Release %s (version %s)",
    ]);
    assert!(created.status.success(), "{:?}", text(&created));
    let annotation = "tag Release 1.2.3-beta.1 (version 1.2.3-beta.1)\n";
    assert_eq!(list(&workspace), annotation);
    assert_eq!(list(&remote), annotation);
    let duplicate = run(&["--dry-run"]);
    assert!(!duplicate.status.success());
    assert!(text(&duplicate).1.contains("already exists locally"));
    let forced = run(&["--force", "--message", "Updated %s"]);
    assert!(forced.status.success(), "{:?}", text(&forced));
    assert_eq!(list(&workspace), "tag Updated 1.2.3-beta.1\n");
    assert_eq!(list(&remote), annotation);
    let failed_push = run(&[
        "--force",
        "--push",
        "--remote",
        "unavailable-local-remote",
        "--message",
        "Local %s",
    ]);
    assert_eq!(
        failed_push.status.code(),
        Some(1),
        "{:?}",
        text(&failed_push)
    );
    assert!(text(&failed_push).1.contains("Git tag push failed"));
    assert_eq!(list(&workspace), "tag Local 1.2.3-beta.1\n");
    assert_eq!(list(&remote), annotation);
}

#[test]
fn plugin_tag_checks_manifest_versions_and_pending_release_changes() {
    let workspace = Workspace::new();
    workspace.init_git();
    workspace.git(&["config", "user.name", "Fixture"]);
    workspace.git(&["config", "user.email", "fixture@example.invalid"]);
    std::fs::create_dir(workspace.path(".claude-plugin")).unwrap();
    std::fs::write(
        workspace.path(".claude-plugin/plugin.json"),
        r#"{"name":"formatter","version":"1.0.0"}"#,
    )
    .unwrap();
    let market = workspace.path(".claude-plugin/marketplace.json");
    std::fs::write(
        &market,
        r#"{"plugins":[{"name":"formatter","source":"./","version":"2.0.0"}]}"#,
    )
    .unwrap();
    workspace.git(&["add", "."]);
    workspace.git(&["-c", "commit.gpgsign=false", "commit", "-qm", "Fixture"]);
    let preview = |flags: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .args(["plugin", "tag", "--dry-run"])
            .args(flags)
            .output()
            .unwrap()
    };
    let mismatch = preview(&["--force"]);
    assert_eq!(mismatch.status.code(), Some(1), "{:?}", text(&mismatch));
    assert!(text(&mismatch).1.contains("Version mismatch"));
    std::fs::write(
        &market,
        r#"{"plugins":[{"name":"formatter","source":"./","version":"1.0.0"}]}"#,
    )
    .unwrap();
    let dirty = preview(&[]);
    assert_eq!(dirty.status.code(), Some(1), "{:?}", text(&dirty));
    assert!(
        text(&dirty)
            .1
            .contains("Uncommitted changes affecting this release")
    );
    let forced_preview = preview(&["--force"]);
    assert!(
        forced_preview.status.success(),
        "{:?}",
        text(&forced_preview)
    );

    let server = FakeAnthropic::answering(&[]);
    let mut terminal = noa_code_command(Some(&server), None);
    terminal.current_dir(&workspace.0);
    let output = terminal_sequence_with_stdout(
        terminal,
        &["--plain"],
        &[
            ("noa-code> ", "/plugin tag --dry-run --force\n"),
            ("Dry run — would create tag formatter--v1.0.0", ""),
            ("noa-code> ", "/exit\n"),
        ],
        true,
    );
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(
        text(&output)
            .1
            .contains("would create tag formatter--v1.0.0")
    );
    assert!(server.requests().is_empty());
}
