use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

#[cfg(target_os = "linux")]
#[test]
fn mcp_imports_selected_desktop_servers_without_overwriting_registrations() {
    for scope in ["local", "user", "project"] {
        let workspace = Workspace::new();
        workspace.init_git();
        let project = workspace.0.canonicalize().unwrap();
        let windows_app_data = r"C:\Users\開発 User\AppData\Roaming";
        let app_data = workspace.path("Windows app data");
        let desktop = app_data.join("Claude");
        let bin = workspace.path("bin");
        std::fs::create_dir_all(&desktop).unwrap();
        std::fs::create_dir(&bin).unwrap();
        let wide = format!("APPDATA={windows_app_data}\r\n")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .map(|byte| format!("\\{byte:03o}"))
            .collect::<String>();
        for (name, body) in [
            (
                "cmd.exe",
                format!(
                    "#!/bin/sh\n[ \"$*\" = '/d /u /c set APPDATA' ] || exit 1\nprintf '{wide}'\n"
                ),
            ),
            (
                "wslpath",
                "#!/bin/sh\n[ \"$1\" = '-u' ] && [ \"$2\" = \"$NOA_TEST_WINDOWS_APPDATA\" ] || exit 1\nprintf '%s\\n' \"$NOA_TEST_WSL_APPDATA\"\n"
                    .into(),
            ),
        ] {
            let path = bin.join(name);
            noa_code_tools::subprocess::write_executable(&path, body).unwrap();
        }
        let source = desktop.join("claude_desktop_config.json");
        let config = json!({"mcpServers":{
            "bad name":{"command":"unused"},
            "broken":{"command":null},
            "job":{"command":"sh","args":["-c","touch ran-server"],"env":{"FIXTURE":"import-value"}},
            "job_1":{"type":"http","url":"https://example.invalid/mcp"},
            "skip":{"command":"unused"},
            "tail_":{"command":"unused"}
        }});
        std::fs::write(&source, config.to_string()).unwrap();
        let profile = workspace.path("profile");
        let global = profile.join(".claude.json");
        std::fs::create_dir(&profile).unwrap();
        std::fs::write(
            &global,
            json!({"mcpServers":{"job":{"command":"existing"}}}).to_string(),
        )
        .unwrap();
        let project_path = workspace.path(".mcp.json");
        std::fs::write(
            &project_path,
            json!({"mcpServers":{"tail_":{"command":"existing"}}}).to_string(),
        )
        .unwrap();
        let command = || {
            let mut command = noa_code_command(None, None);
            command
                .current_dir(&workspace.0)
                .env("CLAUDE_CONFIG_DIR", &profile)
                .env("WSL_DISTRO_NAME", "fixture")
                .env("NOA_TEST_WINDOWS_APPDATA", windows_app_data)
                .env("NOA_TEST_WSL_APPDATA", &app_data)
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()));
            command
        };
        let mut args = vec!["mcp", "add-from-claude-desktop"];
        if scope != "local" {
            args.extend(["-s", scope]);
        }
        let original_global = std::fs::read(&global).unwrap();
        let original_project = std::fs::read(&project_path).unwrap();
        let prompt = "Server numbers (comma-separated), all, or Enter to cancel: ";
        let cancelled = terminal_sequence(command(), &args, &[(prompt, "\n")]);
        assert!(cancelled.status.success(), "{:?}", text(&cancelled));
        assert_eq!(std::fs::read(&global).unwrap(), original_global);
        assert_eq!(std::fs::read(&project_path).unwrap(), original_project);

        let imported = terminal_sequence(
            command(),
            &args,
            &[(prompt, "0\n"), (prompt, "1,2,3,4,6,6\n")],
        );
        let (stdout, stderr) = text(&imported);
        assert!(imported.status.success(), "{stdout}\n{stderr}");
        assert!(stderr.contains("Enter only numbers from the list"));
        assert!(stderr.contains("Skipped Claude Desktop MCP server bad name"));
        assert!(stderr.contains("Skipped Claude Desktop MCP server broken"));
        assert!(stdout.contains("Imported MCP server job as job_2."));
        assert!(stdout.contains("Imported MCP server tail_ as tail_1."));
        assert!(!format!("{stdout}{stderr}").contains("import-value"));
        assert!(!workspace.path("ran-server").exists());
        assert_eq!(
            std::fs::read_to_string(&source).unwrap(),
            config.to_string()
        );
        let user: Value = serde_json::from_slice(&std::fs::read(&global).unwrap()).unwrap();
        let shared: Value = serde_json::from_slice(&std::fs::read(&project_path).unwrap()).unwrap();
        let servers = match scope {
            "user" => &user["mcpServers"],
            "project" => &shared["mcpServers"],
            _ => &user["projects"][project.to_str().unwrap()]["mcpServers"],
        };
        assert_eq!(user["mcpServers"]["job"], json!({"command":"existing"}));
        assert_eq!(shared["mcpServers"]["tail_"], json!({"command":"existing"}));
        assert_eq!(servers["job_2"], config["mcpServers"]["job"]);
        assert_eq!(servers["job_1"], config["mcpServers"]["job_1"]);
        assert_eq!(servers["tail_1"], config["mcpServers"]["tail_"]);
        for name in ["bad name", "broken", "skip"] {
            assert!(servers.get(name).is_none(), "{servers}");
        }
    }
}

#[test]
fn mcp_add_json_reads_stdin_and_resolves_registration_scopes_from_a_subdirectory() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let subdirectory = workspace.path("nested");
    std::fs::create_dir(&subdirectory).unwrap();
    let server = workspace.path("server.sh");
    std::fs::write(&server, MCP_STDIO_FIXTURE).unwrap();
    let command = |directory: &Path| {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .current_dir(directory);
        command
    };
    let register = |args: &[&str], stdin: &str| {
        let mut child = command(&subdirectory)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let definition = json!({"command":"sh","args":[server]}).to_string();
    let added = register(&["mcp", "add-json", "from-stdin", "-"], &definition);
    assert!(added.status.success(), "{:?}", text(&added));
    let get = command(&workspace.0)
        .args(["mcp", "get", "from-stdin"])
        .output()
        .unwrap();
    assert!(get.status.success(), "{:?}", text(&get));
    assert!(text(&get).0.contains("mcp__from-stdin__lookup"));

    let remote = r#"{"type":"streamable-http","url":"${NOA_MCP_FIXTURE_URL}","headers":{"X-Example":"${NOA_MCP_FIXTURE_HEADER}"}}"#;
    let added = register(
        &["mcp", "add-json", "--scope", "project", "remote", "-"],
        remote,
    );
    assert!(added.status.success(), "{:?}", text(&added));
    let websocket = r#"{"type":"ws","url":"wss://example.invalid/mcp","headers":{"Authorization":"Bearer ${NOA_FIXTURE_MCP_TOKEN}"},"alwaysLoad":true}"#;
    let added = register(
        &["mcp", "add-json", "--scope", "project", "events", "-"],
        websocket,
    );
    assert!(added.status.success(), "{:?}", text(&added));
    let saved = std::fs::read(subdirectory.join(".mcp.json")).unwrap();
    let config_file: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(
        config_file["mcpServers"]["remote"],
        serde_json::from_str::<Value>(remote).unwrap()
    );
    assert_eq!(
        config_file["mcpServers"]["events"],
        serde_json::from_str::<Value>(websocket).unwrap()
    );
    for bad in [
        "[]",
        r#"{"url":"https://example.invalid/fixture"}"#,
        r#"{"command":"sh","args":[2]}"#,
        r#"{"type":"ws","url":"https://example.invalid/mcp"}"#,
        r#"{"type":"ws","url":"wss://example.invalid/mcp","headers":{"Sec-WebSocket-Protocol":"other"}}"#,
        r#"{"type":"http","url":"http://127.0.0.1:0/mcp","headersHelper":true}"#,
        r#"{"command":"sh","headersHelper":"printf hello"}"#,
    ] {
        let output = register(
            &["mcp", "add-json", "--scope", "project", "invalid", "-"],
            bad,
        );
        assert!(!output.status.success(), "{:?}", text(&output));
        assert_eq!(
            std::fs::read(subdirectory.join(".mcp.json")).unwrap(),
            saved
        );
    }
    let added = command(&workspace.0)
        .args([
            "mcp",
            "add-json",
            "--scope",
            "project",
            "from-root",
            &definition,
        ])
        .output()
        .unwrap();
    assert!(added.status.success(), "{:?}", text(&added));
    let pending = command(&subdirectory)
        .args(["mcp", "get", "from-root"])
        .output()
        .unwrap();
    assert!(pending.status.success(), "{:?}", text(&pending));
    assert!(text(&pending).0.contains("Project approval required"));
    let removed = command(&subdirectory)
        .args(["mcp", "remove", "from-root"])
        .output()
        .unwrap();
    assert!(removed.status.success(), "{:?}", text(&removed));
    let remaining: Value =
        serde_json::from_slice(&std::fs::read(workspace.path(".mcp.json")).unwrap()).unwrap();
    assert_eq!(remaining["mcpServers"], json!({}));
}

#[test]
fn project_mcp_headers_helper_rechecks_saved_trust_and_masks_credential_environment() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let nested = workspace.path("nested");
    std::fs::create_dir(&nested).unwrap();
    let register = |args: &[&str], cwd: &Path| {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("NOA_MCP_FIXTURE_TOKEN", "synthetic-token")
            .env("NOA_MCP_FIXTURE_LABEL", "ordinary")
            .env("GIT_CONFIG_KEY_0", "fixture.setting")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap()
    };
    let definition = json!({
        "type":"http","url":"http://127.0.0.1:0/mcp/${NOA_MCP_FIXTURE_TOKEN}",
        "headers":{"Authorization":"static-synthetic"},
        "headersHelper":r#"printf '%s\n' "$CLAUDE_CODE_MCP_SERVER_NAME" "$CLAUDE_CODE_MCP_SERVER_URL" "$NOA_MCP_FIXTURE_LABEL" "${NOA_MCP_FIXTURE_TOKEN-unset}" "$GIT_CONFIG_KEY_0" > helper-capture; printf 'output-to-hide'; exit 1"#
    })
    .to_string();
    let added = register(
        &[
            "mcp",
            "add-json",
            "--scope",
            "project",
            "fixture",
            &definition,
        ],
        &workspace.0,
    );
    assert!(added.status.success(), "{:?}", text(&added));
    let set_trust = |trusted| {
        std::fs::write(
            config.path(".claude.json"),
            json!({"projects":{(workspace.0.to_str().unwrap()):{
                "enabledMcpjsonServers":["fixture"],"hasTrustDialogAccepted":trusted,
            }}})
            .to_string(),
        )
        .unwrap();
    };
    set_trust(false);
    let untrusted = register(&["mcp", "get", "fixture"], &nested);
    assert!(untrusted.status.success(), "{:?}", text(&untrusted));
    assert!(text(&untrusted).1.contains("headersHelper not run"));
    assert!(!workspace.path("helper-capture").exists());

    set_trust(true);
    let trusted = register(&["mcp", "get", "fixture"], &nested);
    assert!(trusted.status.success(), "{:?}", text(&trusted));
    let (stdout, stderr) = text(&trusted);
    assert!(
        stdout.contains("MCP headersHelper command failed"),
        "{stdout}"
    );
    assert!(!format!("{stdout}{stderr}").contains("output-to-hide"));
    assert!(!format!("{stdout}{stderr}").contains("synthetic-token"));
    assert_eq!(
        std::fs::read_to_string(workspace.path("helper-capture")).unwrap(),
        "fixture\nhttp://127.0.0.1:0/mcp/REDACTED\nordinary\nunset\nfixture.setting\n"
    );
    assert!(!nested.join("helper-capture").exists());
}

#[test]
fn terminal_mcp_reconnect_all_retries_failed_servers_once() {
    let workspace = Workspace::new();
    workspace.init_git();
    let state = Workspace::new();
    let server = workspace.path("reconnect-fixture.sh");
    let launches = workspace.path("launches");
    std::fs::write(
        &server,
        format!(
            r#"printf '%s\n' "$1" >> "$2"
if [ "$1" = broken ] && [ ! -f failed-once ]; then
    touch failed-once
    exit 1
fi
{MCP_STDIO_FIXTURE}"#
        ),
    )
    .unwrap();
    let definition = |name: &str| json!({"command":"sh","args":[server,name,launches]});
    let settings = state.path(".claude.json");
    std::fs::write(
        &settings,
        json!({"projects":{
            (workspace.0.to_str().unwrap()):{"disabledMcpServers":["off"]}
        }})
        .to_string(),
    )
    .unwrap();
    let definitions = json!({"broken":definition("broken"), "healthy":definition("healthy"), "off":definition("off")}).to_string();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let mut step = 0;
    let output = drive_terminal(
        command,
        &[
            "--plain",
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
            "--mcp-config",
            &definitions,
        ],
        true,
        move |screen| {
            let (end, input) = match step {
                0 => (terminal_prompt(screen, "noa-code> ")?, "/mcp\n"),
                1 if terminal_prompt(screen, "broken  failed").is_some() => (
                    terminal_prompt(screen, "noa-code> ")?,
                    "/mcp reconnect all\n",
                ),
                1 => return Some((terminal_prompt(screen, "noa-code> ")?, "/mcp\n".into())),
                2 => (
                    terminal_prompt(screen, "MCP broken · connected")?,
                    "/mcp reconnect all\n",
                ),
                3 => (
                    terminal_prompt(screen, "No failed MCP servers to reconnect.")?,
                    "/exit\n",
                ),
                _ => return None,
            };
            step += 1;
            Some((end, input.into()))
        },
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let capture = std::fs::read_to_string(launches).unwrap();
    assert_eq!(capture.lines().filter(|line| *line == "broken").count(), 2);
    assert_eq!(capture.lines().filter(|line| *line == "healthy").count(), 1);
    assert!(text(&output).0.contains("off  disabled") || text(&output).1.contains("off  disabled"));
    assert!(!capture.lines().any(|line| line == "off"), "{capture}");
}

#[test]
fn print_mcp_reconnect_all_stays_local() {
    let workspace = Workspace::new();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args(["-p", "/mcp reconnect all"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(
        text(&output)
            .0
            .contains("/mcp reconnect all requires an interactive terminal.")
    );
}

#[test]
fn mcp_reset_project_choices_clears_remembered_answers_and_keeps_other_projects_and_toggles() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let other = Workspace::new();
    let nested = workspace.path("nested");
    std::fs::create_dir(&nested).unwrap();
    let server = workspace.path("server.sh");
    let started = workspace.path("started-servers");
    std::fs::write(
        &server,
        format!("printf '%s\\n' \"$1\" >> \"$2\"\n{MCP_STDIO_FIXTURE}"),
    )
    .unwrap();
    let definition = |name: &str| json!({"command":"sh","args":[server,name,started]});
    std::fs::write(workspace.path(".mcp.json"), json!({"mcpServers":{
        "approved":definition("approved"),"rejected":definition("rejected"),"hidden":definition("hidden")
    }}).to_string()).unwrap();
    let settings = config.path(".claude.json");
    let other_entry =
        json!({"enabledMcpjsonServers":["other"], "disabledMcpjsonServers":["other-denial"]});
    let root = workspace.0.to_str().unwrap();
    let other_root = other.0.to_str().unwrap();
    std::fs::write(
        &settings,
        json!({"projects":{
            (root):{"disabledMcpServers":["hidden"],"enableAllProjectMcpServers":false},
            (other_root):other_entry
        }})
        .to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&nested)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", config.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture");
        command
    };
    let terminal = terminal_sequence(
        command(),
        &["--plain"],
        &[
            ("Type yes to approve: ", "always\n"),
            ("Type yes to approve: ", "no\n"),
            ("noa-code> ", "/exit\n"),
        ],
    );
    assert!(terminal.status.success(), "{:?}", text(&terminal));
    let read = || serde_json::from_slice::<Value>(&std::fs::read(&settings).unwrap()).unwrap();
    let remembered = read();
    assert_eq!(
        remembered["projects"][root]["enabledMcpjsonServers"],
        json!(["approved"])
    );
    assert_eq!(
        remembered["projects"][root]["disabledMcpjsonServers"],
        json!(["rejected"])
    );
    let get = |name| {
        let output = command().args(["mcp", "get", name]).output().unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        text(&output).0
    };
    assert!(get("approved").contains("mcp__approved__lookup"));
    assert!(get("rejected").contains("Project approval rejected"));
    let starts = std::fs::read_to_string(&started).unwrap();
    assert!(!starts.contains("rejected") && !starts.contains("hidden"));
    let reset = command()
        .args(["mcp", "reset-project-choices"])
        .output()
        .unwrap();
    assert!(reset.status.success(), "{:?}", text(&reset));
    let after = read();
    let project = &after["projects"][root];
    for key in [
        "enabledMcpjsonServers",
        "disabledMcpjsonServers",
        "enableAllProjectMcpServers",
    ] {
        assert!(project.get(key).is_none(), "{project}");
    }
    assert_eq!(project["disabledMcpServers"], json!(["hidden"]));
    assert_eq!(after["projects"][other_root], other_entry);
    for name in ["approved", "rejected", "hidden"] {
        assert!(get(name).contains("Project approval required"));
    }
    assert_eq!(std::fs::read_to_string(started).unwrap(), starts);
}

#[test]
fn project_mcp_requires_approval_and_strict_mcp_excludes_it() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let script = workspace.path("server.sh");
    let marker = workspace.path("started");
    std::fs::write(&script, format!("touch started\n{MCP_STDIO_FIXTURE}")).unwrap();
    std::fs::write(
        workspace.path(".mcp.json"),
        json!({"mcpServers":{"example":{"command":"sh","args":[script]}}}).to_string(),
    )
    .unwrap();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        r#"{"enableAllProjectMcpServers":true}"#,
    )
    .unwrap();
    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", &config.0)
            .current_dir(&workspace.0)
            .args(["-p", "/mcp"])
            .args(args)
            .output()
            .unwrap()
    };
    let untrusted = run(&[]);
    assert!(untrusted.status.success(), "{}", text(&untrusted).1);
    assert!(text(&untrusted).0.contains("Project approval required"));
    assert!(!marker.exists());
    let strict = run(&[
        "--strict-mcp-config",
        "--settings",
        r#"{"enableAllProjectMcpServers":true}"#,
    ]);
    assert!(strict.status.success(), "{}", text(&strict).1);
    assert!(text(&strict).0.contains("No MCP servers configured"));
    assert!(!marker.exists());
    let approved = run(&["--settings", r#"{"enabledMcpjsonServers":["example"]}"#]);
    assert!(approved.status.success(), "{}", text(&approved).1);
    assert!(text(&approved).0.contains("mcp__example__lookup"));
    assert!(marker.exists());
}
