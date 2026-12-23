use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

#[test]
fn agents_view_dispatch_selects_the_main_agent_from_a_prefix_or_mention() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let agents = workspace.path(".claude/agents");
    std::fs::create_dir_all(&agents).unwrap();
    for name in ["view-reviewer", "view-default"] {
        std::fs::write(
            agents.join(format!("{name}.md")),
            format!("---\nname: {name}\ndescription: Review fixtures.\n---\nReview fixtures."),
        )
        .unwrap();
    }
    let plugin = workspace.path("dispatch-plugin");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(plugin.join("agents")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"sample"}"#,
    )
    .unwrap();
    std::fs::write(
        plugin.join("agents/audit.md"),
        "---\nname: audit\ndescription: Audit fixtures.\nmodel: sonnet\n---\nAudit fixtures.",
    )
    .unwrap();
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"cat >/dev/null; exit 2",
    }]}]}})
    .to_string();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let output = terminal_sequence(
        command(),
        &[
            "agents",
            "--agent",
            "view-default",
            "--trust-project-instructions",
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "--settings",
            &hooks,
        ],
        &[
            ("New task › ", "view-reviewer Inspect the prefix\r"),
            (
                "view-reviewer Inspect the prefix  ·  ",
                "Inspect with (@sample:audit), please\r",
            ),
            (
                "Inspect with (@sample:audit), please  ·  ",
                "Mail dev@view-reviewer about @unknown\r",
            ),
            ("Mail dev@view-reviewer about @unknown  ·  ", "/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let direct_prompt = "view-reviewer Direct shell launch";
    let direct = command()
        .args([
            "--bg",
            "--agent",
            "view-default",
            "--name",
            direct_prompt,
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "--",
            direct_prompt,
        ])
        .output()
        .unwrap();
    assert!(direct.status.success(), "{}", text(&direct).1);
    let output = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rows.len(), 4);
    let mut actual = std::collections::BTreeMap::new();
    for row in rows {
        let id = row["sessionId"].as_str().unwrap();
        let job = state.path(&format!("noa-code/background-sessions/{id}"));
        let run = std::fs::read_to_string(job.join("current")).unwrap();
        let directory = job.join(format!("run-{run}"));
        let output = directory.join("output");
        let deadline = Instant::now() + Duration::from_secs(5);
        let init = loop {
            let frames = std::fs::read_to_string(&output).unwrap();
            if let Some(init) = frames
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find(|frame| frame["type"] == "system" && frame["subtype"] == "init")
            {
                break init;
            }
            assert!(Instant::now() < deadline, "{row}: {frames}");
            std::thread::sleep(Duration::from_millis(25));
        };
        let stopped = command().args(["stop", id]).output().unwrap();
        assert!(stopped.status.success(), "{}", text(&stopped).1);
        let input = std::fs::read_to_string(directory.join("input")).unwrap();
        let first: Value = serde_json::from_str(input.lines().next().unwrap()).unwrap();
        assert_eq!(first["message"]["content"], row["name"]);
        actual.insert(row["name"].as_str().unwrap().to_owned(), init);
    }
    assert_eq!(
        actual["view-reviewer Inspect the prefix"]["agent"],
        "view-reviewer"
    );
    let audit = &actual["Inspect with (@sample:audit), please"];
    assert_eq!(audit["agent"], "sample:audit");
    assert!(
        audit["model"].as_str().unwrap().contains("sonnet"),
        "{audit}"
    );
    assert_eq!(
        actual["Mail dev@view-reviewer about @unknown"]["agent"],
        "view-default"
    );
    assert_eq!(actual[direct_prompt]["agent"], "view-default");
}

#[test]
fn agents_view_dispatch_routes_directory_mentions_and_preserves_workspace_trust() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let child = workspace.path("child-repo");
    let overlap = workspace.path("overlap");
    let linked = workspace.path(".claude/worktrees/checkout-name");
    let listed = state.path("listed-directory");
    std::fs::create_dir(&listed).unwrap();
    let agents = workspace.path(".claude/agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("overlap.md"),
        "---\nname: overlap\ndescription: Review fixtures.\n---\nReview fixtures.",
    )
    .unwrap();
    workspace.init_git();
    workspace.git(&["add", ".claude/agents/overlap.md"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "register dispatch fixtures",
    ]);
    let child_agents = child.join(".claude/agents");
    std::fs::create_dir_all(&child_agents).unwrap();
    std::fs::write(
        child_agents.join("child-repo.md"),
        "---\nname: child-repo\ndescription: Review fixtures.\n---\nReview fixtures.",
    )
    .unwrap();
    for path in [&child, &overlap] {
        workspace.git(&["init", "-q", path.to_str().unwrap()]);
        workspace.git(&["-C", path.to_str().unwrap(), "add", "."]);
        workspace.git(&[
            "-C",
            path.to_str().unwrap(),
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "fixture",
        ]);
    }
    workspace.git(&[
        "worktree",
        "add",
        "-qb",
        "topic/dispatch",
        linked.to_str().unwrap(),
    ]);
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let output = command()
        .args(["--bg", "--exec", "--name", "Known directory", "--", "true"])
        .current_dir(&listed)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"cat >/dev/null; exit 2",
    }]}]}})
    .to_string();
    let trust = |path: &Path| {
        format!(
            "Trust {} for this background session? [y/N] ",
            path.display()
        )
    };
    let child_trust = trust(&child);
    let linked_trust = trust(&linked);
    let listed_trust = trust(&listed);
    let output = terminal_sequence(
        command(),
        &[
            "agents",
            "--trust-project-instructions",
            "--settings",
            &hooks,
        ],
        &[
            ("New task › ", "Check (@child-repo), please\r"),
            (&child_trust, "n\n"),
            ("Could not start session.", ""),
            ("New task › Check (@child-repo), please", "\r"),
            (&child_trust, "y\n"),
            (
                "Check (@child-repo), please  ·  ",
                "Check @topic/dispatch worktree\r",
            ),
            (&linked_trust, "y\n"),
            (
                "Check @topic/dispatch worktree  ·  ",
                "Check @listed-directory job\r",
            ),
            (&listed_trust, "y\n"),
            ("Check @listed-directory job  ·  ", "Check with @overlap\r"),
            ("Check with @overlap  ·  ", "/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let output = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rows.len(), 5);
    for (title, expected, agent) in [
        ("Check (@child-repo), please", &child, Value::Null),
        ("Check @topic/dispatch worktree", &linked, Value::Null),
        ("Check @listed-directory job", &listed, Value::Null),
        ("Check with @overlap", &workspace.0, json!("overlap")),
    ] {
        let row = rows.iter().find(|row| row["name"] == title).unwrap();
        let id = row["sessionId"].as_str().unwrap();
        let job = state.path(&format!("noa-code/background-sessions/{id}"));
        let run = std::fs::read_to_string(job.join("current")).unwrap();
        let output = job.join(format!("run-{run}/output"));
        let deadline = Instant::now() + Duration::from_secs(5);
        let init = loop {
            let frames = std::fs::read_to_string(&output).unwrap();
            if let Some(init) = frames
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find(|frame| frame["type"] == "system" && frame["subtype"] == "init")
            {
                break init;
            }
            assert!(Instant::now() < deadline, "{row}: {frames}");
            std::thread::sleep(Duration::from_millis(25));
        };
        let stopped = command().args(["stop", id]).output().unwrap();
        assert!(stopped.status.success(), "{}", text(&stopped).1);
        assert_eq!(row["cwd"], json!(expected), "{row}");
        assert_eq!(init["agent"], agent, "{init}");
        let actual = Path::new(init["cwd"].as_str().unwrap());
        assert!(actual.starts_with(expected), "{init}");
    }
}

#[test]
fn agents_view_completes_mentions_at_the_cursor_and_browses_agents_with_tab() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let agents = state.path("agents");
    std::fs::create_dir(&agents).unwrap();
    for name in ["dispatch-audit", "dispatch-review"] {
        std::fs::write(
            agents.join(format!("{name}.md")),
            format!("---\nname: {name}\ndescription: Review fixtures.\n---\nReview fixtures."),
        )
        .unwrap();
    }
    workspace.git(&["init", "-q", "dispatch-repo"]);
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let tail = "junk), please";
    let edit = format!(
        "\x15日本語 (@dis{tail}{}",
        "\x1b[D".repeat(tail.chars().count())
    );
    let completed = "New task › 日本語 (@dispatch-repo), please";
    let output = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("New task › ", "\t"),
            ("> dispatch-audit", "\x1b[B"),
            ("> dispatch-review", "\r"),
            ("New task › @dispatch-review ", &edit),
            ("› @dispatch-audit  ·  Agent", "\x1b[B"),
            ("› @dispatch-repo  ·  Directory", "\t"),
            (completed, "\x1b[F\x15@dispatch-a"),
            ("› @dispatch-audit  ·  Agent", "\x1b"),
            ("New task › @dispatch-a", ""),
            ("Enter open/start", "\x15/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let output = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([])
    );
}
