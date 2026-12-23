use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::bash_batch;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

fn tagging_mod(workspace: &Workspace, name: &str) -> PathBuf {
    let root = workspace.path(name);
    std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(root.join("hooks")).unwrap();
    std::fs::write(
        root.join(".claude-plugin/plugin.json"),
        json!({"name":name}).to_string(),
    )
    .unwrap();
    std::fs::write(
        root.join("hooks/hooks.json"),
        json!({"modules":["./register.js"]}).to_string(),
    )
    .unwrap();
    std::fs::write(
        root.join("hooks/register.js"),
        format!(
            "export function register(on) {{\n  on('prompt.submit', async ($, e, next) => next({{ ...e, text: e.text + ' {name}' }}))\n}}\n"
        ),
    )
    .unwrap();
    root
}

#[test]
fn print_runs_mods_in_the_order_prepend_and_append_plugins_give() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let roots = ["alpha", "beta", "gamma"].map(|name| tagging_mod(&workspace, name));
    let run = |settings: Value| {
        std::fs::write(config.path("settings.json"), settings.to_string()).unwrap();
        let server = FakeAnthropic::answering(&["Done."]);
        let mut command = noa_code_command(Some(&server), None);
        command
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .current_dir(&workspace.0)
            .args(["-p", "--no-session-persistence"]);
        for root in &roots {
            command.arg("--plugin-dir").arg(root);
        }
        let output = command.arg("Order check").output().unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        server.requests()[0]["messages"].to_string()
    };
    assert!(run(json!({})).contains("Order check alpha beta gamma"));
    let ordered = run(json!({
        "prependPlugins": ["gamma@inline"],
        "appendPlugins": ["alpha@inline", "gamma@inline"],
    }));
    assert!(
        ordered.contains("Order check gamma beta alpha"),
        "{ordered}"
    );
}

#[test]
fn workflows_slash_command_and_tool_respect_disable_flag() {
    let workspace = Workspace::new();
    let mut enabled = PrintStream::offline(
        &workspace,
        &["--no-session-persistence", "--model", "claude-sonnet-5-5"],
    );
    enabled.send(json!({"type":"user","message":{"role":"user","content":"/workflows"}}));
    let init = enabled.until("system");
    let tools = init["tools"].as_array().unwrap();
    assert!(
        tools.iter().any(|tool| tool == "Workflow"),
        "expected Workflow tool in {init}"
    );
    let result = enabled.until("result");
    assert_eq!(result["num_turns"], 0, "{result}");
    let text = result["result"].as_str().unwrap();
    assert!(text.contains("/deep-research"), "{text}");

    enabled.send(json!({"type":"user","message":{"role":"user","content":"/workflow-authoring"}}));
    let authoring = enabled.until("result");
    assert!(
        authoring["result"]
            .as_str()
            .unwrap()
            .contains("Dynamic Workflow Authoring Reference"),
        "{authoring}"
    );
    enabled.finish();

    let mut disabled = PrintStream::offline_with_env(
        &workspace,
        &["--no-session-persistence", "--model", "claude-sonnet-5-5"],
        &[("CLAUDE_CODE_DISABLE_WORKFLOWS", "1")],
    );
    disabled.send(json!({"type":"user","message":{"role":"user","content":"/workflows"}}));
    let init = disabled.until("system");
    let tools = init["tools"].as_array().unwrap();
    assert!(
        !tools.iter().any(|tool| tool == "Workflow"),
        "Workflow should be absent when disabled: {init}"
    );
    let result = disabled.until("result");
    assert!(
        result["result"]
            .as_str()
            .unwrap()
            .contains("Dynamic workflows are disabled"),
        "{result}"
    );
    disabled.finish();
}

#[test]
fn code_mode_stays_off_outside_an_interactive_terminal_and_guards_resume() {
    let workspace = Workspace::new();

    let mut print = PrintStream::offline_with_env(
        &workspace,
        &["--no-session-persistence", "--model", "claude-sonnet-5-5"],
        &[("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE", "1")],
    );
    print.send(json!({"type":"user","message":{"role":"user","content":"/workflows"}}));
    let init = print.until("system");
    let tools = init["tools"].as_array().unwrap();
    assert!(
        !tools.iter().any(|tool| tool == "REPL"),
        "Code Mode works only in an interactive terminal session: {init}"
    );
    let _ = print.until("result");
    print.finish();

    let session = workspace.path("code-mode-session.jsonl");
    let mut created = PrintStream::offline(
        &workspace,
        &[
            "--session",
            session.to_str().unwrap(),
            "--model",
            "claude-sonnet-5-5",
        ],
    );
    created.send(json!({"type":"user","message":{"role":"user","content":"/workflows"}}));
    let _ = created.until("system");
    let _ = created.until("result");
    created.finish();
    let saved = std::fs::read_to_string(&session).unwrap();
    let (header, rest) = saved.split_once('\n').unwrap();
    let mut header: Value = serde_json::from_str(header).unwrap();
    header["code_mode"] = json!(true);
    std::fs::write(&session, format!("{header}\n{rest}")).unwrap();

    let mut refused_cmd = noa_code_command(None, None);
    refused_cmd
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .args([
            "exec",
            "--resume",
            session.to_str().unwrap(),
            "--model",
            "claude-sonnet-5-5",
            "hi",
        ])
        .env_remove("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE");
    let refused = refused_cmd.output().unwrap();
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("Code Mode") && stderr.contains("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1"),
        "{stderr}"
    );
}

#[test]
fn workflow_agents_run_with_session_hooks_agent_definitions_and_workspace_cwd() {
    let workspace = Workspace::new();
    let settings = json!({
            "hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command": concat!(
                "cat >> hook-calls.jsonl; printf '\\n' >> hook-calls.jsonl; ",
                "printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",",
                "\"permissionDecision\":\"deny\",\"permissionDecisionReason\":\"no shell in workflows\"}}'"
            )}]}]},
            "permissions":{"allow":["Workflow"]}
    })
    .to_string();
    let script = "export const meta = { name: 'probe', description: 'probe hooks' }\n\
        const shell = await agent('RUN-BASH');\n\
        const explore = await agent('TRY-EDIT', { agentType: 'Explore' });\n\
        const outside = await agent('OUTSIDE', { cwd: '/' }).catch((error) => 'rejected: ' + error.message);\n\
        return { shell, explore, outside }";
    let tool_names = |request: &Value| -> Vec<String> {
        request["tools"]
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|tool| tool["name"].as_str().map(str::to_ascii_lowercase))
                    .collect()
            })
            .unwrap_or_default()
    };
    let has_result = |request: &Value, id: &str| {
        request
            .to_string()
            .contains(&format!("\"tool_use_id\":\"{id}\""))
    };
    let server = FakeAnthropic::serving_requests(
        12,
        move |request| {
            let texts = user_texts(request).join("\n");
            if texts.contains("RUN-BASH") {
                if has_result(request, "b1") {
                    reply("bash done", "end_turn")
                } else {
                    bash_batch(&[("b1", "touch ran.txt")])
                }
            } else if texts.contains("TRY-EDIT") {
                reply(
                    &format!("explored with {}", tool_names(request).join(",")),
                    "end_turn",
                )
            } else if texts.contains("OUTSIDE") {
                reply("ran outside", "end_turn")
            } else if has_result(request, "wf") {
                reply("Workflow launched.", "end_turn")
            } else {
                tool_batch([("wf", "Workflow", json!({"script": script}))])
            }
        },
        || {},
    );
    let mut child = noa_code_command(Some(&server), None)
        .args([
            "exec",
            "--permissions",
            "full",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--model",
            "claude-sonnet-5-5",
            "--settings",
            &settings,
            "start the workflow",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let output = child.wait_with_output().unwrap();
    let (stdout, stderr) = text(&output);
    let requests = server.requests();
    let all = serde_json::to_string(&requests).unwrap();
    let hook_calls =
        std::fs::read_to_string(workspace.path("hook-calls.jsonl")).unwrap_or_default();
    assert!(
        hook_calls.contains("touch ran.txt"),
        "PreToolUse did not see the workflow agent's Bash call\nstdout: {stdout}\nstderr: {stderr}\nrequests: {all}"
    );
    assert!(!workspace.path("ran.txt").exists());
    let explore = requests
        .iter()
        .find(|request| user_texts(request).join("\n").contains("TRY-EDIT"))
        .expect("Explore agent request");
    let tools = tool_names(explore);
    assert!(!tools.is_empty(), "{explore}");
    assert!(
        !tools.iter().any(|tool| tool == "edit" || tool == "write"),
        "Explore must not get editing tools: {tools:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| user_texts(request).join("\n").contains("OUTSIDE")),
        "an agent outside the workspace must not start: {all}"
    );
    assert!(
        all.contains("outside the session's working directories"),
        "{stdout}\n{stderr}\n{all}"
    );
}

#[test]
fn workflow_commands_in_stream_json_run_through_the_workflow_tool_permissions() {
    for (command, expected) in [
        ("/probe hello", "Run the workflow /probe"),
        ("/workflows run probe hello", "Run the workflow /probe"),
    ] {
        let workspace = Workspace::new();
        std::fs::create_dir_all(workspace.path(".claude/workflows")).unwrap();
        std::fs::write(
            workspace.path(".claude/workflows/probe.js"),
            "export const meta = { name: 'probe', description: 'probe' }\nreturn args",
        )
        .unwrap();
        let server = FakeAnthropic::serving_requests(
            2,
            |request| {
                if request.to_string().contains("\"tool_use_id\":\"wf\"") {
                    reply("handled", "end_turn")
                } else {
                    tool_batch([("wf", "Workflow", json!({"name":"probe","args":"hello"}))])
                }
            },
            || {},
        );
        let settings = json!({"permissions":{"deny":["Workflow(probe)"]}}).to_string();
        let mut stream = PrintStream::start_with(
            &workspace,
            &server,
            &["--model", "claude-sonnet-5-5", "--settings", &settings],
        );
        stream.send(json!({"type":"user","message":{"role":"user","content":command}}));
        let result = stream.until("result");
        stream.finish();
        assert_ne!(result["num_turns"], 0, "{command}: {result}");
        let requests = server.requests();
        assert_eq!(requests.len(), 2, "{command}");
        let first = user_texts(&requests[0]).join("\n");
        assert!(
            first.contains(expected) && first.contains("hello"),
            "{command}: {first}"
        );
        let answered = requests[1].to_string();
        assert!(
            answered.contains("\"is_error\":true") && answered.contains("denied"),
            "{command}: {answered}"
        );
    }
}
