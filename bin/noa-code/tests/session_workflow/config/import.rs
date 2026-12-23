use crate::support::cli::noa_code_command;
use crate::support::cli::private;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::Value;

#[test]
fn import_config_previews_then_applies_the_reviewed_codex_files() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let home = workspace.path("home");
    let source = home.join(".codex");
    let target = home.join(".claude");
    std::fs::create_dir_all(source.join("prompts")).unwrap();
    std::fs::create_dir_all(project.join(".agents/skills/guide/references")).unwrap();
    std::fs::write(source.join("AGENTS.md"), "# User instructions\n").unwrap();
    std::fs::write(source.join("prompts/preview.md"), "Preview the patch.\n").unwrap();
    std::fs::write(project.join("AGENTS.md"), "# Project instructions\n").unwrap();
    std::fs::write(
        project.join(".agents/skills/guide/SKILL.md"),
        "---\nname: guide\ndescription: Explains the project\n---\nOpen references/doc.md.\n",
    )
    .unwrap();
    std::fs::write(
        project.join(".agents/skills/guide/references/doc.md"),
        "Project reference.\n",
    )
    .unwrap();
    let command = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&project)
            .env("HOME", &home)
            .env("CODEX_HOME", &source)
            .env("CLAUDE_CONFIG_DIR", &target)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .args(args)
            .output()
            .unwrap()
    };
    let preview = || {
        let output = command(&["import", "codex", "--dry-run"]);
        assert!(output.status.success(), "{:?}", text(&output));
        let stdout = text(&output).0;
        assert!(stdout.contains("commands/preview.md") && stdout.contains(".claude/skills/guide"));
        let digest = stdout.trim().rsplit_once("--yes=").unwrap().1;
        assert_eq!(digest.len(), 64);
        format!("--yes={digest}")
    };
    let before = preview();
    assert!(!target.exists());
    assert!(!project.join("CLAUDE.md").exists());
    std::fs::write(source.join("AGENTS.md"), "# Revised user instructions\n").unwrap();
    let changed = command(&["import", "codex", &before]);
    assert!(!changed.status.success());
    assert!(text(&changed).1.contains("Import plan changed"));
    assert!(!target.exists());
    let output = command(&["import", "codex", &preview()]);
    assert!(output.status.success(), "{:?}", text(&output));
    for (path, expected) in [
        (target.join("CLAUDE.md"), "# Revised user instructions\n"),
        (target.join("commands/preview.md"), "Preview the patch.\n"),
        (project.join("CLAUDE.md"), "# Project instructions\n"),
        (
            project.join(".claude/skills/guide/references/doc.md"),
            "Project reference.\n",
        ),
    ] {
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        assert!(private(&path));
    }
    let repeated = command(&["import", "codex", "--dry-run"]);
    assert!(
        text(&repeated)
            .0
            .contains("No new configuration to import.")
    );
}

#[test]
fn import_config_slash_previews_cursor_rules_and_keeps_existing_mcp() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let home = workspace.path("home");
    let target = home.join(".claude");
    std::fs::create_dir_all(project.join(".cursor/rules")).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        project.join(".cursor/rules/paths.mdc"),
        "---\nglobs: src/**/*.rs\nalwaysApply: false\n---\nPrefer checked arithmetic.\n",
    )
    .unwrap();
    std::fs::write(
        project.join(".cursor/mcp.json"),
        r#"{"mcpServers":{"existing":{"url":"https://other.invalid/mcp"},"remote":{"url":"https://fixture.invalid/mcp","headers":{"Authorization":"Bearer ${IMPORT_TEST_TOKEN}"}},"skipped":{"url":"https://fixture.invalid/mcp","headers":{"Authorization":"Bearer private-placeholder"}}}}"#,
    )
    .unwrap();
    std::fs::write(
        project.join(".mcp.json"),
        r#"{"mcpServers":{"existing":{"type":"stdio","command":"existing"}}}"#,
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&project)
            .env("HOME", &home)
            .env("CLAUDE_CONFIG_DIR", &target)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm");
        command
    };
    let preview = command()
        .args(["-p", "/import cursor --dry-run"])
        .output()
        .unwrap();
    assert!(preview.status.success(), "{:?}", text(&preview));
    let report = text(&preview).0;
    assert!(report.contains("Already exists") && report.contains("Skipped MCP server skipped"));
    assert!(!report.contains("private-placeholder"));
    assert!(!project.join(".claude").exists());
    let approval = report.lines().last().unwrap().split_once("run ").unwrap().1;
    let applied = command().args(["-p", approval]).output().unwrap();
    assert!(applied.status.success(), "{:?}", text(&applied));
    let rules = std::fs::read_to_string(project.join(".claude/rules/paths.md")).unwrap();
    assert_eq!(
        noa_code_core::frontmatter::rule_parts(&rules),
        ("Prefer checked arithmetic.\n", vec!["src/**/*.rs".into()])
    );
    let mcp: Value =
        serde_json::from_slice(&std::fs::read(project.join(".mcp.json")).unwrap()).unwrap();
    assert_eq!(mcp["mcpServers"]["existing"]["command"], "existing");
    assert_eq!(mcp["mcpServers"]["remote"]["type"], "http");
    assert_eq!(
        mcp["mcpServers"]["remote"]["headers"]["Authorization"],
        "Bearer ${IMPORT_TEST_TOKEN}"
    );
    assert!(mcp["mcpServers"].get("skipped").is_none());
}
