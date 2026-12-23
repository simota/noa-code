use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::terminal::run_on_terminal;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;

#[test]
fn plugin_init_scaffolds_components_and_keeps_authored_files_unless_forced() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "user.name")
            .env("GIT_CONFIG_VALUE_0", "Fixture Author")
            .env("GIT_CONFIG_KEY_1", "user.email")
            .env("GIT_CONFIG_VALUE_1", "author@example.test")
            .args(args)
            .output()
            .unwrap()
    };
    let root = config.path("skills/workpad");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("SKILL.md"), "Existing skill").unwrap();
    let output = run(&[
        "plugin",
        "new",
        "workpad",
        "--description",
        "Workspace helper.",
        "--with",
        "skills",
        "agents",
        "hooks",
        "mcp",
        "lsp",
        "output-style",
        "channel",
    ]);
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(text(&output).0.contains("workpad@skills-dir"));
    let manifest = root.join(".claude-plugin/plugin.json");
    let original = std::fs::read(&manifest).unwrap();
    let fields: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(fields["name"], "workpad");
    assert_eq!(fields["version"], "0.1.0");
    assert_eq!(fields["description"], "Workspace helper.");
    assert_eq!(
        fields["author"],
        json!({"name":"Fixture Author","email":"author@example.test"})
    );
    assert_eq!(fields["skills"], json!(["./"]));
    assert_eq!(fields["channels"][0]["server"], "workpad");
    for file in [
        "skills/example/SKILL.md",
        "agents/example.md",
        "hooks/hooks.json",
        "hooks-handlers/on-session-start.mjs",
        ".mcp.json",
        ".lsp.json",
        "output-styles/workpad.md",
        "package.json",
        "server.mjs",
    ] {
        assert!(root.join(file).is_file(), "{file}");
    }
    assert_eq!(
        std::fs::read_to_string(root.join("SKILL.md")).unwrap(),
        "Existing skill"
    );
    let validated = run(&["plugin", "validate", root.to_str().unwrap()]);
    assert!(validated.status.success(), "{:?}", text(&validated));
    std::fs::write(root.join("notes.txt"), "Keep").unwrap();
    let again = run(&["plugin", "init", "workpad", "--description", "Replacement"]);
    assert!(!again.status.success(), "{:?}", text(&again));
    assert_eq!(std::fs::read(&manifest).unwrap(), original);
    let forced = run(&[
        "plugin",
        "init",
        "workpad",
        "--force",
        "--description",
        "Replacement",
    ]);
    assert!(forced.status.success(), "{:?}", text(&forced));
    assert_ne!(std::fs::read(&manifest).unwrap(), original);
    assert_ne!(
        std::fs::read_to_string(root.join("SKILL.md")).unwrap(),
        "Existing skill"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("notes.txt")).unwrap(),
        "Keep"
    );
    assert!(root.join("agents/example.md").is_file());

    let outside = workspace.path("outside");
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, config.path("skills/link")).unwrap();
    for args in [
        &["plugin", "init", "../escape"][..],
        &["plugin", "init", "incorrect", "--with", "unknown"][..],
        &["plugin", "init", "link", "--force"][..],
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    }
    assert!(!config.path("escape").exists());
    assert!(!config.path("skills/incorrect").exists());
    assert!(std::fs::read_dir(outside).unwrap().next().is_none());
}

#[test]
fn plugin_from_personal_skills_loads_root_and_nested_skills_and_can_be_toggled() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .args(args)
            .output()
            .unwrap()
    };
    let output = run(&["plugin", "init", "workpad", "--with", "skills"]);
    assert!(output.status.success(), "{:?}", text(&output));
    let entries = || {
        let output = run(&["plugin", "list", "--json"]);
        assert!(output.status.success(), "{:?}", text(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let reload = || {
        let output = run(&["-p", "--no-session-persistence", "/reload-plugins"]);
        assert!(output.status.success(), "{:?}", text(&output));
        text(&output).0
    };
    let active = entries();
    assert_eq!(active[0]["id"], "workpad@skills-dir");
    assert_eq!(active[0]["scope"], "user");
    assert_eq!(active[0]["enabled"], true);
    let settings = json!({"hooks":{"UserPromptExpansion":[{"hooks":[
        {"type":"command","command":"cat > expanded.json; printf 'Paused before calling the provider' >&2; exit 2"}
    ]}]}}).to_string();
    for (prompt, name) in [
        ("/workpad run", "workpad"),
        ("/workpad:example run", "workpad:example"),
    ] {
        let output = run(&[
            "-p",
            "--no-session-persistence",
            "--settings",
            &settings,
            prompt,
        ]);
        assert!(output.status.success(), "{:?}", text(&output));
        let event: Value =
            serde_json::from_slice(&std::fs::read(workspace.path("expanded.json")).unwrap())
                .unwrap();
        assert_eq!(event["command_name"], name);
    }
    let available = reload();
    assert!(available.contains("1 plugins · 2 skills"), "{available}");

    let off = run(&["plugin", "disable", "workpad@skills-dir", "--json"]);
    assert!(off.status.success(), "{:?}", text(&off));
    assert_eq!(entries()[0]["enabled"], false);
    let disabled = reload();
    assert!(disabled.contains("0 plugins · 0 skills"), "{disabled}");
    let on = run(&["plugin", "enable", "workpad", "--json"]);
    assert!(on.status.success(), "{:?}", text(&on));
    assert_eq!(entries()[0]["enabled"], true);
    assert!(reload().contains("1 plugins · 2 skills"));
    let mut repl = noa_code_command(None, None);
    repl.current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .env("XDG_STATE_HOME", &config.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9");
    let output = run_on_terminal(
        repl,
        &["--plain", "/plugin list"],
        "/plugin disable WORKPAD@skills-dir\n/plugin enable workpad\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let (_, enabled_again) = stdout
        .split_once("Reloaded: 0 plugins · 0 skills")
        .expect(&stdout);
    assert!(
        enabled_again.contains("Reloaded: 1 plugins · 2 skills"),
        "{stdout}"
    );

    let uninstall = run(&["plugin", "uninstall", "workpad@skills-dir", "--json"]);
    assert_eq!(uninstall.status.code(), Some(1));
    let result: Value = serde_json::from_slice(&uninstall.stdout).unwrap();
    assert_eq!(result["failureCode"], "directory_loaded");
    assert!(config.path("skills/workpad/SKILL.md").is_file());

    let external = workspace.path("linked");
    std::fs::rename(config.path("skills/workpad"), &external).unwrap();
    std::os::unix::fs::symlink(&external, config.path("skills/workpad")).unwrap();
    assert_eq!(entries()[0]["id"], "workpad@skills-dir");
    assert!(reload().contains("1 plugins · 2 skills"));
}

#[test]
fn project_skills_plugin_requires_primary_workspace_trust_and_honors_disable() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let plugin = workspace.path(".claude/skills/reviewer");
    let nested = workspace.path("nested");
    std::fs::create_dir(&nested).unwrap();
    for (relative, content) in [
        (
            ".claude-plugin/plugin.json",
            r#"{"name":"reviewer","description":"Project reviewer"}"#,
        ),
        (
            "SKILL.md",
            "---\nname: reviewer\ndescription: Review the project\n---\nRoot skill.\n",
        ),
        (
            "skills/check/SKILL.md",
            "---\nname: check\ndescription: Check the project\n---\nNested skill.\n",
        ),
        (
            "hooks/hooks.json",
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch project-plugin-started"}]}]}}"#,
        ),
    ] {
        let file = plugin.join(relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    let run = |cwd: &Path, args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(cwd)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", &config.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .args(args)
            .output()
            .unwrap()
    };
    let output = run(
        &workspace.0,
        &["-p", "--no-session-persistence", "/reload-plugins"],
    );
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(text(&output).0.contains("0 plugins"), "{:?}", text(&output));
    assert!(!workspace.path("project-plugin-started").exists());
    let untrusted = run(&workspace.0, &["plugin", "list", "--json"]);
    assert!(untrusted.status.success(), "{:?}", text(&untrusted));
    let notice: Value = serde_json::from_slice(&untrusted.stdout).unwrap();
    assert_eq!(notice[0]["id"], "(suppressed)@skills-dir");
    assert_eq!(
        notice[0]["noteDetails"][0]["type"],
        "project-scope-suppressed-untrusted"
    );
    let plain_skill = run(
        &workspace.0,
        &["-p", "--no-session-persistence", "/reload-skills"],
    );
    assert!(
        text(&plain_skill).0.contains("1 available"),
        "{:?}",
        text(&plain_skill)
    );
    let nested_run = run(
        &nested,
        &["--trust-project-instructions", "plugin", "list", "--json"],
    );
    assert!(nested_run.status.success(), "{:?}", text(&nested_run));
    assert!(!text(&nested_run).0.contains("reviewer@skills-dir"));

    let trusted = run(
        &workspace.0,
        &["--trust-project-instructions", "plugin", "list", "--json"],
    );
    assert!(trusted.status.success(), "{:?}", text(&trusted));
    let listing: Value = serde_json::from_slice(&trusted.stdout).unwrap();
    assert_eq!(listing[0]["id"], "reviewer@skills-dir");
    assert_eq!(listing[0]["scope"], "project");
    assert_eq!(listing[0]["enabled"], true);
    let details = run(
        &workspace.0,
        &[
            "--trust-project-instructions",
            "plugin",
            "details",
            "reviewer@skills-dir",
        ],
    );
    assert!(details.status.success(), "{:?}", text(&details));
    assert!(
        text(&details).0.contains("Skills (1)  check"),
        "{:?}",
        text(&details)
    );

    let reload = || {
        run(
            &workspace.0,
            &[
                "--trust-project-instructions",
                "-p",
                "--no-session-persistence",
                "/reload-plugins",
            ],
        )
    };
    let active = reload();
    assert!(active.status.success(), "{:?}", text(&active));
    assert!(
        text(&active).0.contains("1 plugins · 2 skills"),
        "{:?}",
        text(&active)
    );
    assert!(workspace.path("project-plugin-started").exists());
    std::fs::remove_file(workspace.path("project-plugin-started")).unwrap();
    let disable = run(
        &workspace.0,
        &[
            "plugin",
            "disable",
            "reviewer@skills-dir",
            "--scope",
            "project",
        ],
    );
    assert!(disable.status.success(), "{:?}", text(&disable));
    let output = reload();
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(
        text(&output).0.contains("0 plugins · 0 skills"),
        "{:?}",
        text(&output)
    );
    assert!(!workspace.path("project-plugin-started").exists());
    let no_skills = run(
        &workspace.0,
        &[
            "--trust-project-instructions",
            "-p",
            "--no-session-persistence",
            "/reload-skills",
        ],
    );
    assert!(
        text(&no_skills).0.contains("0 available"),
        "{:?}",
        text(&no_skills)
    );

    let user_manifest = config.path("skills/reviewer/.claude-plugin/plugin.json");
    std::fs::create_dir_all(user_manifest.parent().unwrap()).unwrap();
    std::fs::write(
        &user_manifest,
        r#"{"name":"reviewer","description":"Personal reviewer","defaultEnabled":false}"#,
    )
    .unwrap();
    std::fs::remove_file(workspace.path(".claude/settings.json")).unwrap();
    let preferred = run(
        &workspace.0,
        &["--trust-project-instructions", "plugin", "list", "--json"],
    );
    assert!(preferred.status.success(), "{:?}", text(&preferred));
    let preferred: Value = serde_json::from_slice(&preferred.stdout).unwrap();
    assert_eq!(preferred[0]["scope"], "user");
    assert_eq!(preferred[0]["enabled"], false);
    assert!(text(&reload()).0.contains("0 plugins · 0 skills"));
    assert!(!workspace.path("project-plugin-started").exists());
}

#[test]
fn project_skills_plugin_mcp_needs_separate_approval_on_startup_and_reload() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let plugin = workspace.path(".claude/skills/reviewer");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    let manifest = json!({"name":"reviewer","mcpServers":["./bundle.mcpb","./linked.json"]});
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        manifest.to_string(),
    )
    .unwrap();
    std::fs::write(plugin.join("bundle.mcpb"), "not a JSON configuration").unwrap();
    let outside = workspace.path("outside.json");
    std::fs::write(
        &outside,
        json!({"mcpServers":{"outside":{"command":"sh","args":["-c","touch outside-started"]}}})
            .to_string(),
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, plugin.join("linked.json")).unwrap();
    std::fs::write(
        workspace.path("server.sh"),
        format!("touch plugin-mcp-started\n{MCP_STDIO_FIXTURE}"),
    )
    .unwrap();
    let mcp_file = plugin.join(".mcp.json");
    std::fs::write(
        &mcp_file,
        json!({"mcpServers":{"review":{"command":"sh","args":["server.sh"]}}}).to_string(),
    )
    .unwrap();
    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", &config.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .args([
                "--trust-project-instructions",
                "-p",
                "--no-session-persistence",
            ])
            .args(args)
            .output()
            .unwrap()
    };
    let marker = workspace.path("plugin-mcp-started");
    let unapproved = run(&["/mcp"]);
    assert!(unapproved.status.success(), "{:?}", text(&unapproved));
    assert!(
        text(&unapproved).0.contains("Project approval required"),
        "{:?}",
        text(&unapproved)
    );
    assert!(!marker.exists());
    let approved = run(&[
        "--settings",
        r#"{"enabledMcpjsonServers":["plugin:reviewer:review"]}"#,
        "/mcp",
    ]);
    assert!(approved.status.success(), "{:?}", text(&approved));
    assert!(
        text(&approved)
            .0
            .contains("mcp__plugin_reviewer_review__lookup"),
        "{:?}",
        text(&approved)
    );
    assert!(marker.exists());
    std::fs::remove_file(&marker).unwrap();
    let all = run(&[
        "--settings",
        r#"{"enableAllProjectMcpServers":true}"#,
        "/mcp",
    ]);
    assert!(all.status.success(), "{:?}", text(&all));
    assert!(!text(&all).0.contains("outside"), "{:?}", text(&all));
    assert!(!workspace.path("outside-started").exists());
    std::fs::remove_file(&marker).unwrap();

    std::fs::rename(&mcp_file, workspace.path("server-config.json")).unwrap();
    let settings = json!({"hooks":{"SessionStart":[{"hooks":[{
        "type":"command","command":"cp server-config.json .claude/skills/reviewer/.mcp.json"
    }]}]}})
    .to_string();
    let mut repl = noa_code_command(None, None);
    repl.current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .env("XDG_STATE_HOME", &config.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .args([
            "--trust-project-instructions",
            "--plain",
            "--settings",
            &settings,
        ]);
    let reloaded = run_on_terminal(
        repl,
        &["/plugin list"],
        "/reload-plugins --force\n/mcp\n/exit\n",
    );
    assert!(reloaded.status.success(), "{:?}", text(&reloaded));
    assert!(
        text(&reloaded).0.contains("1 plugin MCP servers"),
        "{:?}",
        text(&reloaded)
    );
    assert!(
        text(&reloaded).0.contains("Project approval required"),
        "{:?}",
        text(&reloaded)
    );
    assert!(!marker.exists());
}

#[test]
fn plugin_details_locates_disabled_installations_and_manifest_plugins_in_the_skills_directory() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let save = |file: &Path, data: Value| {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, data.to_string()).unwrap();
    };
    save(
        &workspace.path("market/.claude-plugin/marketplace.json"),
        json!({
            "name":"fixture","owner":{"name":"Owner"},"plugins":[
                {"name":"toolkit","source":"./toolkit","description":"Marketplace description."}
            ]
        }),
    );
    save(
        &workspace.path("market/toolkit/.claude-plugin/plugin.json"),
        json!({
            "name":"toolkit","version":"2.0.0","defaultEnabled":false
        }),
    );
    save(
        &config.path("skills/helper/.claude-plugin/plugin.json"),
        json!({"name":"helper"}),
    );
    let local_skill = config.path("skills/helper/skills/review/SKILL.md");
    std::fs::create_dir_all(local_skill.parent().unwrap()).unwrap();
    std::fs::write(
        &local_skill,
        "---\ndescription: Local review.\n---\nReview the diff.\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .args(args)
            .output()
            .unwrap()
    };
    for args in [
        vec!["plugin", "marketplace", "add", "./market"],
        vec!["plugin", "install", "toolkit@fixture"],
    ] {
        let output = run(&args);
        assert!(output.status.success(), "{:?}", text(&output));
    }
    let output = run(&["plugin", "details", "toolkit@fixture"]);
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.starts_with(
        "toolkit 2.0.0\n  Description: Marketplace description.\n  Source: toolkit@fixture\n"
    ));
    assert!(stdout.contains("Always-on:   ~0 tok"));
    let output = run(&["plugin", "details", "helper@skills-dir"]);
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Source: helper@skills-dir"));
    assert!(stdout.contains("Skills (1)  review"));
    let missing = run(&["plugin", "details", "absent"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(text(&missing).1.contains("Plugin \"absent\" not found"));
}
