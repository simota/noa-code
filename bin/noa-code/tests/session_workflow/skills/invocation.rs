use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn native_project_skills_expand_in_print_mode_and_plain_interactive_mode() {
    let workspace = Workspace::new();
    let folder = workspace.path(".claude/skills/migrate-component");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        "---\nname: migrate\ndisable-model-invocation: true\n---\nMigrate $0 from $ARGUMENTS[1] to $2.",
    ).unwrap();
    let cwd = workspace.0.to_str().unwrap();
    let server = FakeAnthropic::answering(&["First.", "Second."]);
    let print = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            cwd,
            "--tools=",
            "--",
            "/migrate SearchBar JS TS",
        ],
        "",
    );
    assert!(print.status.success(), "{}", text(&print).1);
    let repl = noa_code(
        Some(&server),
        &["--plain", "--cwd", cwd],
        "/migrate-component Filter CSS SCSS\n/exit\n",
    );
    assert!(repl.status.success(), "{}", text(&repl).1);
    let requests = server.requests();
    let first = user_texts(&requests[0]);
    let second = user_texts(&requests[1]);
    assert!(
        first[0].contains("Migrate SearchBar from JS to TS."),
        "{first:?}"
    );
    assert!(
        second[0].contains("Migrate Filter from CSS to SCSS."),
        "{second:?}"
    );
}

#[test]
fn interactive_status_lists_ignored_skill_tools_once_and_retains_them_after_clear() {
    let workspace = Workspace::new();
    workspace.init_git();
    for (name, header) in [
        (
            "ignored-skill",
            "allowed-tools: Bash(touch status-marker)\n",
        ),
        ("not-invoked", "allowed-tools: Bash(touch status-marker)\n"),
        ("ordinary-skill", ""),
    ] {
        let skill = workspace.path(".claude/skills").join(name);
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            format!("---\ndescription: Fixture\n{header}---\n!`touch status-marker`\n"),
        )
        .unwrap();
    }
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm");
    let entry = "/ignored-skill (project) · allowManagedPermissionRulesOnly";
    let failure = "Shell command permission check failed";
    let mut steps = [
        ("", "/status\r"),
        ("Session status", "/ordinary-skill\r"),
        (failure, "/ignored-skill\r"),
        (failure, "/status\r"),
        (entry, "/ignored-skill\r"),
        (failure, "/status\r"),
        (entry, "/clear\r"),
        ("Started a new conversation.", "/status\r"),
        (entry, "/exit\r"),
    ]
    .into_iter()
    .peekable();
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--permission-mode",
            "default",
            "--managed-settings",
            r#"{"allowManagedPermissionRulesOnly":true}"#,
        ],
        true,
        move |output| {
            let (marker, response) = *steps.peek()?;
            let start = if marker.is_empty() {
                0
            } else {
                terminal_prompt(output, marker)?
            };
            let end = terminal_prompt(&output[start..], "Enter send")?;
            steps.next();
            Some((start + end, response.into()))
        },
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let status: Vec<_> = screen.split("Session status").skip(1).collect();
    assert_eq!(status.len(), 4, "{screen}");
    assert!(
        !status[0].contains("allowed-tools ignored this session"),
        "{screen}"
    );
    for page in &status[1..] {
        assert_eq!(page.matches(entry).count(), 1, "{page}");
        assert!(!page.contains("/not-invoked (project)"), "{page}");
        assert!(!page.contains("/ordinary-skill (project)"), "{page}");
    }
    assert!(!workspace.path("status-marker").exists());
}

#[test]
fn cached_marketplace_skill_grants_match_official_source_identity_under_parent_policy() {
    for (market, source, parent_override, runs) in [
        (
            "claude-plugins-official",
            json!({"source":"github","repo":"anthropics/claude-plugins-official"}),
            false,
            true,
        ),
        (
            "claude-plugins-official",
            json!({"source":"github","repo":"anthropics/claude-plugins-official","ref":"main"}),
            false,
            false,
        ),
        (
            "claude-plugins-official",
            json!({"source":"git","url":"https://github.com/anthropics/claude-plugins-official.git"}),
            false,
            true,
        ),
        (
            "renamed",
            json!({"source":"github","repo":"anthropics/claude-plugins-official"}),
            true,
            false,
        ),
        (
            "claude-plugins-community",
            json!({"source":"github","repo":"anthropics/claude-plugins-community"}),
            false,
            false,
        ),
    ] {
        let workspace = Workspace::new();
        workspace.init_git();
        let config = workspace.path("config");
        let registry = config.join("plugins");
        let cache = registry.join("cache").join(market).join("sample/1.0.0");
        let location = registry.join("marketplaces").join(market);
        std::fs::create_dir_all(location.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(cache.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(cache.join("skills/check")).unwrap();
        std::fs::write(
            location.join(".claude-plugin/marketplace.json"),
            json!({"name":market,"owner":{"name":"Fixture"},"plugins":[
                {"name":"sample","source":"./sample","version":"1.0.0"}
            ]})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            cache.join(".claude-plugin/plugin.json"),
            r#"{"name":"sample","version":"1.0.0"}"#,
        )
        .unwrap();
        std::fs::write(
            cache.join("skills/check/SKILL.md"),
            "---\ndescription: Fixture\nallowed-tools: Bash(touch marketplace-marker)\n---\n!`touch marketplace-marker`\n",
        )
        .unwrap();
        let id = format!("sample@{market}");
        std::fs::write(
            registry.join("known_marketplaces.json"),
            json!({(market):{"source":source,"installLocation":location}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            registry.join("installed_plugins.json"),
            json!({"version":2,"plugins":{
                (&id):[{"scope":"user","installPath":cache,"version":"1.0.0"}]
            }})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            config.join("settings.json"),
            json!({"enabledPlugins":{(&id):true}}).to_string(),
        )
        .unwrap();
        let mut parent = json!({"allowManagedPermissionRulesOnly":true});
        if parent_override {
            parent["extraKnownMarketplaces"] = json!({(market):{"source":source}});
            parent["strictKnownMarketplaces"] = json!([source]);
        }
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", config)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .args(["-p", "--permission-mode", "default", "--managed-settings"])
            .arg(parent.to_string())
            .arg("/sample:check")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert_eq!(
            workspace.path("marketplace-marker").exists(),
            runs,
            "{market}: {source}\n{stdout}\n{stderr}"
        );
        assert_eq!(
            stdout.contains("Shell command permission check failed"),
            !runs,
            "{stdout}\n{stderr}"
        );
    }
}

#[test]
fn slash_skill_allowed_tools_authorize_only_matching_injection_without_overriding_policy() {
    let workspace = Workspace::new();
    workspace.init_git();
    let folder = workspace.path(".claude/skills/fixture-check");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("SKILL.md");
    let marker = workspace.path("skill-marker");
    let cases: &[(&str, &[&str], bool)] = &[
        ("", &[], false),
        (
            "allowed-tools: Read Bash(touch ${CLAUDE_PROJECT_DIR}/skill-marker), Grep\n",
            &[],
            true,
        ),
        (
            "allowed-tools:\n  - Bash(touch ${CLAUDE_PROJECT_DIR}/skill-marker)\n",
            &["--settings", r#"{"permissions":{"ask":["Bash(touch *)"]}}"#],
            false,
        ),
        (
            "allowed-tools: [Bash(touch ${CLAUDE_PROJECT_DIR}/skill-marker)]\n",
            &["--disallowedTools=Bash(touch *)"],
            false,
        ),
        (
            "allowed-tools: Bash(touch ${CLAUDE_PROJECT_DIR}/skill-marker)\n",
            &[
                "--managed-settings",
                r#"{"allowManagedPermissionRulesOnly":true}"#,
            ],
            false,
        ),
        (
            "allowed-tools: Bash(touch ${CLAUDE_PROJECT_DIR}/skill-marker)\ndisallowed-tools: Bash\n",
            &[],
            true,
        ),
    ];
    for (header, flags, runs) in cases {
        if marker.exists() {
            std::fs::remove_file(&marker).unwrap();
        }
        std::fs::write(
            &file,
            format!(
                "---\ndescription: Check a fixture\n{header}---\n!`touch ${{CLAUDE_PROJECT_DIR}}/skill-marker`\n"
            ),
        )
        .unwrap();
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("XDG_STATE_HOME", &workspace.0)
            .args(["-p", "--permission-mode", "default"])
            .args(*flags)
            .arg("/fixture-check")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert_eq!(marker.exists(), *runs, "{header} {flags:?}\n{stderr}");
        assert_eq!(
            stdout.contains("Shell command permission check failed"),
            !runs,
            "{header} {flags:?}\n{stdout}\n{stderr}",
        );
        if !runs {
            assert!(output.status.success(), "{stderr}");
            assert!(stderr.is_empty(), "{stderr}");
        }
    }
}

#[test]
fn slash_skill_shell_failure_returns_a_local_result_on_json_and_keeps_stream_input_open() {
    let workspace = Workspace::new();
    workspace.init_git();
    let folder = workspace.path(".claude/skills/fixture-check");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        "---\ndescription: Check a fixture\nallowed-tools: Bash\n---\n!`echo $0; exit 7`\n!`sleep 30; touch cancelled-marker`\n",
    )
    .unwrap();
    let flags = ["--permission-mode", "default"];
    let prompt = "/fixture-check result";
    let expected = "Shell command failed for pattern \"!`echo result; exit 7`\": [stderr]\nresult";
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .args(["-p", "--output-format", "json"])
        .args(flags)
        .arg(prompt)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(result["type"], "result");
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["num_turns"], 0);
    assert!(result["stop_reason"].is_null());
    assert_eq!(result["result"], expected);
    assert!(!workspace.path("cancelled-marker").exists());

    let mut stream = PrintStream::offline(&workspace, &flags);
    let send = |stream: &mut PrintStream, text| {
        stream.send(json!({"type":"user","message":{"role":"user","content":text}}));
    };
    send(&mut stream, prompt);
    let assistant = stream.until("assistant");
    assert_eq!(assistant["message"]["model"], "<synthetic>");
    assert_eq!(assistant["message"]["content"][0]["text"], expected);
    assert_eq!(
        assistant["local_command_source"],
        format!("<local-command-stderr>{expected}</local-command-stderr>"),
    );
    assert_eq!(
        assistant["local_command_run"],
        json!({"command":"fixture-check","args":"result"})
    );
    assert_eq!(assistant["local_command_outcome"], json!({"kind":"failed"}));
    let result = stream.until("result");
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["num_turns"], 0);
    assert_eq!(result["is_error"], false);
    assert_eq!(result["result"], expected);
    assert!(!workspace.path("cancelled-marker").exists());
    send(&mut stream, "/context");
    let next = stream.until("result");
    assert_eq!(next["local_command"], "context");
    assert_eq!(next["session_id"], result["session_id"]);
    stream.finish();
}

#[test]
fn skill_shell_hook_stops_the_invocation_before_any_command_runs() {
    let workspace = Workspace::new();
    let folder = workspace.path(".claude/skills/fixture-check");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        "---\ndescription: Check a fixture\n---\n!`touch ran-first`\n!`touch ran-second`\n",
    )
    .unwrap();
    let stop = json!({"continue":false,"stopReason":"fixture shell stopped"});
    let settings = json!({"hooks":{"PreSkillShellCommand":[{"matcher":"Bash","hooks":[{
        "type":"command","if":"Bash(touch ran-second)",
        "command":format!("cat > shell-hook.json; printf '%s' '{stop}'")
    }]}]}})
    .to_string();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--permission-mode",
            "default",
            "--allowedTools",
            "Bash(touch ran-first),Bash(touch ran-second)",
            "--settings",
            &settings,
            "/fixture-check",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    assert!(
        stdout.contains("Operation stopped by hook: fixture shell stopped"),
        "{stdout}"
    );
    assert!(!workspace.path("ran-first").exists());
    assert!(!workspace.path("ran-second").exists());
    let payload: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("shell-hook.json")).unwrap()).unwrap();
    assert_eq!(payload["hook_event_name"], "PreSkillShellCommand");
    assert_eq!(payload["command_name"], "fixture-check");
    assert_eq!(payload["tool_input"]["command"], "touch ran-second");
    assert_eq!(payload["invoked_by"], "user");
}

#[test]
fn a_forked_slash_skill_uses_its_agent_without_the_parent_history() {
    let workspace = Workspace::new();
    let folder = workspace.path(".claude/skills/research");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        "---\ncontext: fork\nagent: researcher\nmodel: haiku\neffort: low\ndisallowed-tools: Bash\n---\nInvestigate $0 with PRIVATE_SKILL_INSTRUCTIONS.",
    )
    .unwrap();
    let agents = r#"{"researcher":{"description":"Research a task","prompt":"CONFIGURED_RESEARCH_ROLE","model":"sonnet","tools":["Read","Bash"],"background":true}}"#;
    let server = FakeAnthropic::answering(&[
        "Root's first response.",
        "Researcher's result.",
        "Root's final response.",
    ]);
    let run = noa_code(
        Some(&server),
        &[
            "--plain",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--tools=Agent,Skill,Read,Bash",
            "--agents",
            agents,
        ],
        "Previous root conversation.\n/research cache\n/exit\n",
    );
    assert!(run.status.success(), "{}", text(&run).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let child = user_texts(&requests[1]);
    assert_eq!(child.len(), 1);
    assert!(child[0].contains("Investigate cache with PRIVATE_SKILL_INSTRUCTIONS."));
    assert!(!child[0].contains("Previous root conversation."));
    assert!(
        requests[1]["system"]
            .to_string()
            .contains("CONFIGURED_RESEARCH_ROLE")
    );
    assert_eq!(requests[1]["model"], "claude-haiku-5-5");
    assert_eq!(requests[1]["output_config"]["effort"], "low");
    assert_eq!(requests[1]["tools"][0]["name"], "read");
    assert_eq!(requests[1]["tools"].as_array().unwrap().len(), 1);
    let parent = user_texts(&requests[2]).join("\n");
    assert!(parent.contains("Previous root conversation."));
    assert!(parent.contains("Researcher's result."));
    assert!(!parent.contains("PRIVATE_SKILL_INSTRUCTIONS"));
}

#[test]
fn print_uses_the_personal_skill_from_home_or_the_config_override() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    for (path, body) in [
        (
            "home/.claude/skills/check/SKILL.md",
            "Home check for $ARGUMENTS",
        ),
        ("override/skills/check/SKILL.md", "Override for $ARGUMENTS"),
        ("project/.claude/skills/check/SKILL.md", "Project check"),
    ] {
        let file = workspace.path(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
    }
    let server = FakeAnthropic::answering(&["Home.", "Override.", "Literal."]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&project)
        .env("HOME", workspace.path("home"))
        .env("XDG_CONFIG_HOME", workspace.path("config"))
        .env_remove("CLAUDE_CONFIG_DIR")
        .args(["-p", "--no-session-persistence"]);
    let first = command.arg("/check default").output().unwrap();
    assert!(first.status.success(), "{}", text(&first).1);

    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&project)
        .env("HOME", workspace.path("home"))
        .env("XDG_CONFIG_HOME", workspace.path("config"))
        .env("CLAUDE_CONFIG_DIR", workspace.path("override"))
        .args(["-p", "--no-session-persistence", "/check custom"]);
    let second = command.output().unwrap();
    assert!(second.status.success(), "{}", text(&second).1);
    let third = command.arg("--disable-slash-commands").output().unwrap();
    assert!(third.status.success(), "{}", text(&third).1);

    let requests = server.requests();
    assert!(user_texts(&requests[0])[0].contains("Home check for default"));
    assert!(user_texts(&requests[1])[0].contains("Override for custom"));
    assert!(user_texts(&requests[2])[0].ends_with("/check custom"));
    assert!(!requests[2]["tools"].to_string().contains("skill:check"));
}
