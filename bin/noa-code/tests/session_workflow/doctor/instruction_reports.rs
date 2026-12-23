use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;

#[test]
fn skill_doctor_reports_listed_skills_and_usage_from_a_resumed_session() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    for (name, description) in [
        ("lint", "Review formatting and lints"),
        ("tests", "Run unit tests"),
    ] {
        let skill = config.join("skills").join(name);
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            format!("---\ndescription: {description}\n---\nfixture-only-body\n"),
        )
        .unwrap();
    }
    std::fs::write(config.join("settings.json"), r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"touch hook-must-not-run"}]}]}}"#).unwrap();
    let path = workspace.path("conversation.jsonl");
    drop(
        noa_code_agent::Session::create(
            &path,
            noa_code_agent::SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-5-5".into(),
                effort: "high".into(),
                permissions: "workspace-write".into(),
                compaction: false,
                system: String::new(),
                agent: None,
            },
        )
        .unwrap(),
    );
    let mut log = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(log, "{}", json!({"message":{"role":"user","blocks":[{"type":"text","text":"/lint\n\n<selected_skill name=\"lint\">\nRead the source\n</selected_skill>"}]}})).unwrap();
    writeln!(log, "{}", json!({"message":{"role":"assistant","blocks":[{"type":"text","text":"Done."}]},"stop":"end_turn"})).unwrap();
    drop(log);
    let before = std::fs::read(&path).unwrap();
    for command in ["/skill-doctor", "/doctor"] {
        let output = noa_code_command(None, None)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &config)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .current_dir(&workspace.0)
            .args([
                "-p",
                "--resume",
                path.to_str().unwrap(),
                "--output-format",
                "json",
                command,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["local_command"], &command[1..]);
        assert_eq!(result["num_turns"], 0);
        let report = result["result"].as_str().unwrap();
        assert!(report.contains("tests · 0 invocations · about"), "{report}");
        assert!(report.contains("lint · 1 invocation"), "{report}");
        assert_eq!(report.contains("Active hooks: 1"), command == "/doctor");
        assert!(!report.contains("hook-must-not-run"), "{report}");
        assert!(!report.contains("fixture-only-body"), "{report}");
    }
    assert!(!workspace.path("hook-must-not-run").exists());
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn doctor_reports_duplicate_instructions_with_source_lines_and_honors_sources() {
    let workspace = Workspace::new();
    let user = workspace.path("config");
    std::fs::create_dir(&user).unwrap();
    std::fs::create_dir_all(workspace.path(".claude/rules")).unwrap();
    std::fs::write(user.join("CLAUDE.md"), "<!-- Personal comment -->\n# Personal\n\nAudit generated artifacts before deployment.\n\n```\nOnly a fenced example.\n```\n").unwrap();
    std::fs::write(workspace.path("CLAUDE.md"), "# Project\n\n- Audit generated artifacts before deployment.\n\n```\nOnly a fenced example.\n```\n").unwrap();
    std::fs::write(
        workspace.path("CLAUDE.local.md"),
        "# Local\n\nAudit generated artifacts\nbefore deployment.\n",
    )
    .unwrap();
    std::fs::write(
        workspace.path(".claude/rules/always.md"),
        "---\ndescription: Review\n---\n\nAudit generated artifacts before deployment.\n",
    )
    .unwrap();
    std::fs::write(
        workspace.path(".claude/rules/conditional.md"),
        "---\npaths: ['src/**']\n---\nAudit generated artifacts before deployment.\n",
    )
    .unwrap();
    let report = |sources, resume: Option<&Path>| {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &user)
            .env("CLAUDE_CONFIG_DIR", &user)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .current_dir(&workspace.0)
            .args([
                "-p",
                "--output-format",
                "json",
                "--trust-project-instructions",
                "--setting-sources",
                sources,
            ]);
        if let Some(path) = resume {
            command.arg("--resume").arg(path);
        }
        let output = command.arg("/doctor").output().unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["num_turns"], 0);
        result["result"].as_str().unwrap().to_owned()
    };
    let all = report("user,project,local", None);
    assert!(
        all.contains("Repeated instruction blocks: 1 across 4 inspected files"),
        "{all}"
    );
    for location in [
        ".claude/rules/always.md:5",
        "CLAUDE.local.md:3-4",
        "CLAUDE.md:3",
        "config/CLAUDE.md:4",
    ] {
        assert!(all.contains(location), "missing {location:?} in {all}");
    }
    for hidden in [
        "conditional.md:",
        "Audit generated",
        "fenced example",
        "Personal comment",
        "active instruction snapshot differs",
    ] {
        assert!(!all.contains(hidden), "{all}");
    }
    let project = report("project", None);
    assert!(
        project.contains("Repeated instruction blocks: 1 across 2 inspected files"),
        "{project}"
    );
    assert!(!project.contains("CLAUDE.local.md:"), "{project}");
    assert!(!project.contains("config/CLAUDE.md:"), "{project}");

    let snapshot = workspace.path("saved-instructions.jsonl");
    drop(noa_code_agent::Session::create(&snapshot, noa_code_agent::SessionConfig {
        cwd: workspace.0.clone(), provider: "anthropic".into(), model: "claude-sonnet-5-5".into(),
        effort: "high".into(), permissions: "workspace-write".into(), compaction: false,
        system: "Fixture system.\n\n<project_instructions file=\"CLAUDE.md\">\nArchived instruction body.\n</project_instructions>".into(),
        agent: None,
    }).unwrap());
    let before = std::fs::read(&snapshot).unwrap();
    let resumed = report("user,project,local", Some(&snapshot));
    assert!(
        resumed.contains("The active instruction snapshot differs"),
        "{resumed}"
    );
    assert!(
        resumed.contains("Repeated instruction blocks: 1 across 4 inspected files"),
        "{resumed}"
    );
    assert!(!resumed.contains("Archived instruction body"), "{resumed}");
    assert_eq!(std::fs::read(snapshot).unwrap(), before);
}

#[test]
fn doctor_prompt_audit_is_a_builtin_expansion_and_honors_the_hook() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let settings = json!({"hooks":{"UserPromptExpansion":[{
        "matcher":"^doctor$", "hooks":[{"type":"command","command":"cat > audit-hook.json; printf 'audit paused' >&2; exit 2"}]
    }]}});
    let prompt = "/checkup prompt-audit docs/My Guide.md";
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &config)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .current_dir(&workspace.0);
        command
    };
    let output = command()
        .args([
            "-p",
            "--output-format",
            "json",
            "--settings",
            &settings.to_string(),
            prompt,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["num_turns"], 0);
    assert_eq!(
        report["result"],
        "UserPromptExpansion operation blocked by hook:\naudit paused"
    );
    let hook: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("audit-hook.json")).unwrap()).unwrap();
    assert_eq!(hook["command_name"], "doctor");
    assert_eq!(hook["command_args"], "prompt-audit docs/My Guide.md");
    assert_eq!(hook["command_source"], "builtin");

    let disabled = command()
        .args([
            "-p",
            "--output-format",
            "json",
            "--settings",
            r#"{"skillOverrides":{"doctor":"off"}}"#,
            prompt,
        ])
        .output()
        .unwrap();
    assert!(disabled.status.success(), "{:?}", text(&disabled));
    let report: Value = serde_json::from_slice(&disabled.stdout).unwrap();
    assert_eq!(report["num_turns"], 0);
    assert_eq!(report["result"], "The /doctor command is disabled.");

    for disabled in [
        r#"{"disableBundledSkills":true}"#,
        r#"{"skillOverrides":{"claude-api":"off"}}"#,
    ] {
        let output = command()
            .args([
                "-p",
                "--output-format",
                "json",
                "--settings",
                disabled,
                prompt,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["num_turns"], 0);
        assert_eq!(
            report["result"],
            "The /doctor prompt-audit command requires the claude-api bundled skill."
        );
    }
}
