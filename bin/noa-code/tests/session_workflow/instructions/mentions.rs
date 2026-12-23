use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::mcp_fixtures::MCP_RESOURCE_FIXTURE;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn repl_attaches_mcp_resource_content_while_print_keeps_the_mention_as_text() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_RESOURCE_FIXTURE).unwrap();
    let config = json!({"mcpServers":{"example":{"command":"sh","args":[script]}}}).to_string();
    let server = FakeAnthropic::answering(&["Read.", "Received."]);
    let prompt = "Summarize @example:docs://guide and @example:docs://guide.";
    let repl = noa_code(
        Some(&server),
        &[
            "repl",
            "--plain",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--mcp-config",
            &config,
            "--strict-mcp-config",
        ],
        &format!("{prompt}\n/exit\n"),
    );
    assert!(repl.status.success(), "{}", text(&repl).1);
    let print = noa_code(
        Some(&server),
        &[
            "-p",
            prompt,
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--mcp-config",
            &config,
            "--strict-mcp-config",
        ],
        "",
    );
    assert!(print.status.success(), "{}", text(&print).1);
    let requests = server.requests();
    let repl = requests[0]["messages"][0]["content"].as_array().unwrap();
    let print = requests[1]["messages"][0]["content"].as_array().unwrap();
    assert_eq!(repl.len(), 2);
    assert_eq!(
        repl[1],
        json!({"type":"text","text":"MCP resource @example:docs://guide\nGuide contents."})
    );
    assert_eq!(print.len(), 1);
    assert!(print[0]["text"].as_str().unwrap().ends_with(prompt));
}

#[test]
fn print_attaches_local_mentions_to_the_prompt_and_respects_read_denials() {
    let workspace = Workspace::new();
    let image = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x00\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";
    std::fs::write(workspace.path("sample image.gif"), image).unwrap();
    std::fs::write(workspace.path("guide.txt"), "Workspace guide.").unwrap();
    std::fs::write(workspace.path("private.txt"), "File body to exclude.").unwrap();
    std::fs::create_dir_all(workspace.path("reports/archive")).unwrap();
    std::fs::write(
        workspace.path("reports/current.md"),
        "Report body to exclude.",
    )
    .unwrap();
    std::fs::write(
        workspace.path("reports/private.md"),
        "Report marked private.",
    )
    .unwrap();
    let prompt = r#"Compare @"sample image.gif" and @guide.txt, then @private.txt and @reports/."#;
    let run = |disabled| {
        let id = if disabled {
            "550e8400-e29b-41d4-a716-446655440011"
        } else {
            "550e8400-e29b-41d4-a716-446655440010"
        };
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
            .env(
                "CLAUDE_CODE_DISABLE_FILE_MENTIONS",
                if disabled { "1" } else { "0" },
            )
            .env("CLAUDE_CONFIG_DIR", workspace.path("claude-config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--session-id",
                id,
                "--model",
                "claude-sonnet-4-6",
                "--settings",
                r#"{"permissions":{"deny":["Read(./private.txt)","Read(./reports/private.md)"]}}"#,
                prompt,
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success(), "{:?}", text(&output));
        let log = workspace.path(&format!("noa-code/sessions/{id}/print.jsonl"));
        let journal = std::fs::read(&log)
            .unwrap_or_else(|error| panic!("{}: {error}; {:?}", log.display(), text(&output)));
        serde_json::Deserializer::from_slice(&journal)
            .into_iter::<Value>()
            .map(Result::unwrap)
            .find(|record| record["message"]["role"] == "user")
            .expect("saved user prompt")["message"]["blocks"]
            .clone()
    };
    let content = run(false);
    let blocks = content.as_array().unwrap();
    assert!(blocks[0]["text"].as_str().unwrap().ends_with(prompt));
    let visual = blocks
        .iter()
        .find(|block| block["type"] == "image")
        .unwrap();
    assert_eq!(visual["media_type"], "image/gif");
    assert_eq!(
        visual["data"],
        "R0lGODlhAQABAIAAAAAAAP///yH5BAAAAAAALAAAAAABAAEAAAICRAEAOw=="
    );
    assert!(content.to_string().contains("Workspace guide."));
    assert!(!content.to_string().contains("File body to exclude."));
    assert!(
        blocks.iter().any(|block| {
            block["text"] == "Directory listing for reports\narchive/\ncurrent.md"
        })
    );
    assert!(!content.to_string().contains("Report body to exclude."));
    let disabled = run(true);
    let disabled = disabled.as_array().unwrap();
    assert!(disabled.iter().any(|block| {
        block["text"]
            .as_str()
            .is_some_and(|text| text.ends_with(prompt))
    }));
    assert!(
        disabled
            .iter()
            .any(|block| block["type"] == "model_context")
    );
    assert!(disabled.iter().all(|block| block["type"] != "image"));
    assert!(!disabled.iter().any(|block| {
        block["text"]
            .as_str()
            .is_some_and(|text| text.contains("Workspace guide."))
    }));
}

#[test]
fn file_mentions_attach_requested_line_ranges_with_workspace_permissions() {
    let workspace = Workspace::new();
    std::fs::write(
        workspace.path("design notes.txt"),
        "before selection\nchosen line\nnext line\nafter selection\n",
    )
    .unwrap();
    std::fs::write(workspace.path("blocked.txt"), "excluded body\n").unwrap();
    let server = FakeAnthropic::serving(vec![reply("Reviewed", "end_turn")]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--settings",
            r#"{"permissions":{"deny":["Read(./blocked.txt)"]}}"#,
            r"Review @design\ notes.txt#L2-3 and @blocked.txt#L1",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    let attached = user_texts(&requests[0]).join("\n");
    assert!(
        attached
            .contains("Attached file design notes.txt (lines 2-3)\n2\tchosen line\n3\tnext line"),
        "{attached}"
    );
    for excluded in ["before selection", "after selection", "excluded body"] {
        assert!(!attached.contains(excluded), "{attached}");
    }
}

#[test]
fn file_mentions_load_nested_guides_in_order_and_keep_them_once_after_resume() {
    use noa_code_agent::{AutoCompactionBoundary, MessageLog, Session};
    use noa_code_core::{Block, Message, Provider, Role, StopReason, TokenUsage};

    let workspace = Workspace::new();
    std::fs::create_dir_all(workspace.path("src/feature/.claude")).unwrap();
    std::fs::create_dir_all(workspace.path(".claude/rules")).unwrap();
    for (path, body) in [
        ("CLAUDE.md", "Startup guide only. @startup-rules.md"),
        ("startup-rules.md", "Imported at startup."),
        (
            ".claude/rules/text.md",
            "---\npaths: '*.txt'\n---\nText-file rule. @../../src/text-notes.md",
        ),
        ("src/text-notes.md", "Imported by the text-file rule."),
        ("src/CLAUDE.md", "Parent guide for source files."),
        (
            "src/feature/CLAUDE.md",
            "Feature guide for the fixture. @../nested-rules.md @excluded-rules.md",
        ),
        ("src/nested-rules.md", "Imported from the feature guide."),
        (
            "src/feature/excluded-rules.md",
            "Excluded import for the fixture.",
        ),
        (
            "src/feature/CLAUDE.local.md",
            "Local notes for the fixture.",
        ),
        (
            "src/feature/.claude/CLAUDE.md",
            "Excluded guide for the fixture.",
        ),
        ("src/feature/file.txt", "Attached file body."),
    ] {
        std::fs::write(workspace.path(path), body).unwrap();
    }
    let id = "550e8400-e29b-41d4-a716-446655440019";
    let run = |args: &[&str]| {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
            .env_remove("CLAUDE_CODE_DISABLE_CLAUDE_MDS")
            .env_remove("CLAUDE_CODE_DISABLE_FILE_MENTIONS")
            .env("CLAUDE_CONFIG_DIR", workspace.path("claude-config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "-p",
                "--model",
                "claude-sonnet-4-6",
                "--trust-project-instructions",
                "--settings",
                r#"{"claudeMdExcludes":["**/src/feature/.claude/CLAUDE.md","**/src/feature/excluded-rules.md"]}"#,
            ])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success(), "{:?}", text(&output));
        assert!(
            text(&output).1.contains("cannot build request"),
            "{:?}",
            text(&output)
        );
    };
    let log = workspace.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let journal = || std::fs::read_to_string(&log).unwrap();
    run(&["--session-id", id, "Inspect @src/feature/file.txt."]);
    let first = journal();
    let parent = first
        .find("Parent guide for source files.")
        .expect("parent instructions");
    let child = first
        .find("Feature guide for the fixture.")
        .expect("feature instructions");
    let local = first
        .find("Local notes for the fixture.")
        .expect("local instructions");
    let imported = first
        .find("Imported from the feature guide.")
        .expect("imported instructions");
    assert!(parent < child && child < imported && imported < local);
    assert!(
        first.find("Text-file rule.").unwrap()
            < first.find("Imported by the text-file rule.").unwrap()
    );
    assert!(!first.contains("Excluded guide for the fixture."));
    assert!(!first.contains("Excluded import for the fixture."));
    assert_eq!(first.matches("Startup guide only.").count(), 1);
    assert_eq!(first.matches("Imported at startup.").count(), 1);

    run(&["--resume", id, "Revisit @src/feature/file.txt."]);
    let resumed = journal();
    assert!(resumed.contains("Revisit @src/feature/file.txt."));
    assert_eq!(resumed.matches("Feature guide for the fixture.").count(), 1);
    assert_eq!(
        resumed.matches("Imported from the feature guide.").count(),
        1
    );
    assert_eq!(resumed.matches("Attached file body.").count(), 2);
    assert_eq!(
        resumed.matches("Imported by the text-file rule.").count(),
        1
    );

    let mut saved = Session::open(&log).unwrap();
    saved
        .record_model_reply(
            &Message {
                role: Role::Assistant,
                blocks: vec![Block::Opaque {
                    provider: Provider::Anthropic,
                    raw: json!({"type":"compaction","content":"Earlier reads summarized."}),
                }],
            },
            &StopReason::EndTurn,
            TokenUsage::default(),
            Some(AutoCompactionBoundary { pre_tokens: None }),
        )
        .unwrap();
    drop(saved);
    let compacted = journal();
    assert!(compacted.starts_with(&resumed));
    run(&[
        "--resume",
        id,
        "After compaction, inspect @src/feature/file.txt.",
    ]);
    let loaded_again = journal();
    let appended = loaded_again.strip_prefix(&compacted).unwrap();
    assert!(appended.contains("Feature guide for the fixture."));
    assert!(appended.contains("Imported from the feature guide."));
    assert!(appended.contains("Text-file rule."));
    assert!(!appended.contains("Startup guide only."));
    run(&["--resume", id, "Read @src/feature/file.txt again."]);
    assert_eq!(
        journal().matches("Feature guide for the fixture.").count(),
        2
    );
}

#[test]
fn instructions_loaded_command_hooks_observe_delivered_guides_without_controlling_the_turn() {
    let workspace = Workspace::new();
    std::fs::create_dir_all(workspace.path(".claude/rules")).unwrap();
    std::fs::create_dir(workspace.path("src")).unwrap();
    for (path, body) in [
        ("CLAUDE.md", "Project guide. @AGENTS.md"),
        ("CLAUDE.local.md", "Local guide."),
        ("AGENTS.md", "Imported guide."),
        (
            ".claude/rules/source.md",
            "---\npaths: 'src/*.txt'\n---\nSource rule.",
        ),
        ("src/CLAUDE.md", "Nested guide. @details.md"),
        ("src/details.md", "Imported nested details."),
        ("src/a.txt", "First file."),
        ("src/b.txt", "Second file."),
    ] {
        std::fs::write(workspace.path(path), body).unwrap();
    }
    let hooks = json!({"hooks":{"InstructionsLoaded":[
        {"matcher":"session_start|nested_traversal|path_glob_match|include","hooks":[{"type":"command","command":"cat >> instruction-events.jsonl; printf '%s\\n' '{\"continue\":false,\"systemMessage\":\"ignored fixture output\"}'; exit 2"}]},
        {"matcher":"compact","hooks":[{"type":"command","command":"touch unexpected-instruction-event"}]}
    ]}}).to_string();
    let id = "550e8400-e29b-41d4-a716-446655440024";
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
        .env_remove("CLAUDE_CODE_DISABLE_CLAUDE_MDS")
        .env_remove("CLAUDE_CODE_DISABLE_FILE_MENTIONS")
        .env("CLAUDE_CONFIG_DIR", workspace.path("claude-config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "Inspect @src/a.txt and @src/b.txt",
            "--model",
            "claude-sonnet-4-6",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--settings",
            &hooks,
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(stderr.contains("cannot build request"), "{stderr}");
    assert!(!format!("{stdout}{stderr}").contains("ignored fixture output"));
    assert!(!workspace.path("unexpected-instruction-event").exists());

    let events = std::fs::read_to_string(workspace.path("instruction-events.jsonl"))
        .expect("instruction hook output");
    let events = events
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(events.len(), 6, "{events:?}");
    let event = |name: &str, reason: &str, memory: &str| {
        let file = workspace.path(name);
        let event = events
            .iter()
            .find(|event| event["file_path"] == file.to_str().unwrap())
            .unwrap();
        assert_eq!(event["hook_event_name"], "InstructionsLoaded");
        assert_eq!(event["cwd"], workspace.0.to_str().unwrap());
        assert_eq!(event["session_id"], id);
        assert_eq!(event["permission_mode"], "default");
        assert_eq!(
            event["transcript_path"],
            workspace
                .path(&format!("noa-code/sessions/{id}/print.jsonl"))
                .to_str()
                .unwrap()
        );
        assert_eq!(event["load_reason"], reason);
        assert_eq!(event["memory_type"], memory);
        event
    };
    assert!(
        event("CLAUDE.md", "session_start", "Project")
            .get("trigger_file_path")
            .is_none()
    );
    event("CLAUDE.local.md", "session_start", "Local");
    assert_eq!(
        event("AGENTS.md", "include", "Project")["parent_file_path"],
        workspace.path("CLAUDE.md").to_str().unwrap()
    );
    let trigger = workspace.path("src/a.txt");
    assert_eq!(
        event("src/CLAUDE.md", "nested_traversal", "Project")["trigger_file_path"],
        trigger.to_str().unwrap()
    );
    let scoped = event(".claude/rules/source.md", "path_glob_match", "Project");
    assert_eq!(scoped["globs"], json!(["src/*.txt"]));
    assert_eq!(scoped["trigger_file_path"], trigger.to_str().unwrap());
    assert_eq!(
        event("src/details.md", "include", "Project")["parent_file_path"],
        workspace.path("src/CLAUDE.md").to_str().unwrap()
    );
}

#[test]
fn print_uses_only_previously_approved_external_instruction_imports() {
    use std::os::unix::fs::PermissionsExt;

    let workspace = Workspace::new();
    let project = workspace.path("project");
    let state = workspace.path("noa-code/local-permissions");
    let rules = project.join(".claude/rules");
    let shared_rules = workspace.path("shared-rules");
    let claude_config = workspace.path("claude-config");
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::create_dir_all(claude_config.join("rules")).unwrap();
    std::fs::create_dir(&shared_rules).unwrap();
    std::fs::write(rules.join("local-rule.md"), "Local rule body.").unwrap();
    std::fs::write(shared_rules.join("common-rule.md"), "Shared rule body.").unwrap();
    let dual_rule = shared_rules.join("dual-rule.md");
    std::fs::write(&dual_rule, "Personal and project link to one rule.").unwrap();
    std::os::unix::fs::symlink(&dual_rule, claude_config.join("rules/dual.md")).unwrap();
    std::fs::write(
        shared_rules.join("scoped-rule.md"),
        "---\npaths: '*.rs'\n---\nScoped rule body.",
    )
    .unwrap();
    std::os::unix::fs::symlink(&shared_rules, rules.join("linked")).unwrap();
    let external = workspace.path("shared.md");
    std::fs::write(&external, "Shared operator conventions.").unwrap();
    std::fs::write(project.join("CLAUDE.md"), "Start here. @../shared.md").unwrap();
    let report = |settings: &str| {
        let output = noa_code_command(None, None)
            .current_dir(&project)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
            .env_remove("CLAUDE_CODE_DISABLE_CLAUDE_MDS")
            .env("CLAUDE_CONFIG_DIR", &claude_config)
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "-p",
                "/context all",
                "--model",
                "claude-sonnet-4-6",
                "--no-session-persistence",
                "--trust-project-instructions",
                "--settings",
                settings,
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let (stdout, stderr) = text(&output);
        assert!(stdout.contains("CLAUDE.md"));
        assert!(stdout.contains("local-rule.md"));
        assert!(!stderr.contains("Allow external"), "{stderr}");
        stdout
    };
    let pending = report("{}");
    assert!(!pending.contains("shared.md"));
    assert!(!pending.contains("common-rule.md"));
    assert!(!state.join("instruction-imports.json").exists());
    std::fs::create_dir_all(&state).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = state.join("instruction-imports.json");
    let decide = |approved| {
        std::fs::write(
            &path,
            json!({project.to_str().unwrap(): approved}).to_string(),
        )
        .unwrap();
    };
    decide(false);
    let rejected = report("{}");
    assert!(!rejected.contains("shared.md"));
    assert!(!rejected.contains("common-rule.md"));
    decide(true);
    let accepted = report("{}");
    assert!(accepted.contains("shared.md"));
    assert!(accepted.contains("common-rule.md"));
    assert!(!accepted.contains("scoped-rule.md"));
    assert_eq!(accepted.matches("dual-rule.md").count(), 1);
    for pattern in ["**/.claude/rules/linked/*.md", "**/shared-rules/*.md"] {
        let excluded = report(&json!({"claudeMdExcludes":[pattern]}).to_string());
        assert!(!excluded.contains("common-rule.md"));
    }
    let policy = json!({"permissions":{"blockReadsOutsideWorkingDirectories":true}});
    let restricted = report(&policy.to_string());
    assert!(!restricted.contains("shared.md"));
    assert!(!restricted.contains("common-rule.md"));
}

#[test]
fn model_lists_then_reads_mcp_resources_using_the_server_permission() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_RESOURCE_FIXTURE).unwrap();
    let config = json!({"mcpServers":{"example":{"command":"sh","args":[script]}}}).to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("list", "ListMcpResourcesTool", json!({}))]),
        tool_batch([(
            "read",
            "ReadMcpResourceTool",
            json!({"server":"example","uri":"docs://guide"}),
        )]),
        reply("Guide read.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "Read the guide",
            "--mcp-config",
            &config,
            "--strict-mcp-config",
            "--allowedTools=mcp__example",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let list: Value = serde_json::from_str(
        requests[1]["messages"][2]["content"][0]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        list,
        json!([{"server":"example","uri":"docs://guide","name":"Guide","mimeType":"text/plain"}])
    );
    let read: Value = serde_json::from_str(
        requests[2]["messages"][4]["content"][0]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        read,
        json!({"contents":[{"uri":"docs://guide","text":"Guide contents."}]})
    );
}
