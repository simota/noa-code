use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_PROMPT_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::time::Duration;

#[test]
fn command_prompt_hook_blocks_before_expansion_and_hides_the_submitted_text() {
    let workspace = Workspace::new();
    let reply = json!({"decision":"block","reason":"fixture policy","hookSpecificOutput":{
        "hookEventName":"UserPromptSubmit","suppressOriginalPrompt":true
    }});
    let settings = json!({"hooks":{"UserPromptSubmit":[{"matcher":"ignored","hooks":[{
        "type":"command","command":format!("cat > submitted.json; printf '%s' '{reply}'")
    }]}]}});
    let prompt = "/mcp__unavailable__missing submitted arguments";
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--output-format",
            "json",
            "--settings",
            &settings.to_string(),
            prompt,
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["num_turns"], 0);
    assert_eq!(
        result["result"],
        "UserPromptSubmit operation blocked by hook:\nfixture policy"
    );
    let input: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("submitted.json")).unwrap()).unwrap();
    assert_eq!(input["prompt"], prompt);
    assert_eq!(input["hook_event_name"], "UserPromptSubmit");
    assert_eq!(input["session_id"], result["session_id"]);
}

#[test]
fn terminal_skill_stacks_apply_expansion_hooks_before_running_each_skill() {
    for (blocked, stop) in [
        (None, false),
        (Some("stack-first"), false),
        (Some("stack-second"), false),
        (Some("stack-second"), true),
    ] {
        let workspace = Workspace::new();
        workspace.init_git();
        for (name, effort) in [("stack-first", "high"), ("stack-second", "xhigh")] {
            let folder = workspace.path(".claude/skills").join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join("SKILL.md"),
                format!(
                    "---\ndescription: Fixture\nallowed-tools: Bash(touch *)\neffort: {effort}\n---\n!`touch {name}-$ARGUMENTS`\n"
                ),
            )
            .unwrap();
        }
        let hooks: Vec<_> = ["stack-first", "stack-second"]
            .into_iter()
            .map(|name| {
                let mut command = format!("cat > {name}.json");
                if blocked == Some(name) {
                    if stop {
                        let reply = json!({"continue":false,"stopReason":"fixture blocked"});
                        command.push_str(&format!("; printf '%s' '{reply}'"));
                    } else {
                        command.push_str("; printf 'fixture blocked' >&2; exit 2");
                    }
                }
                json!({"matcher":format!("^{name}$"),"hooks":[{"type":"command","command":command}]})
            })
            .collect();
        let settings = json!({"hooks":{
            "UserPromptSubmit":[{"hooks":[{"type":"command","command":"cat > submitted.json"}]}],
            "UserPromptExpansion":hooks,
        }})
        .to_string();
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm");
        let prompt = "/stack-first /stack-second shared";
        let first_allowed = blocked != Some("stack-first");
        let ready_after = if first_allowed {
            "Model request failed"
        } else {
            "fixture blocked"
        };
        let mut sent = false;
        let session = workspace.path("session.jsonl");
        let output = drive_terminal(
            command,
            &[
                "--trust-project-instructions",
                "--permission-mode",
                "default",
                "--model",
                "claude-sonnet-5-5",
                "--effort",
                "medium",
                "--session",
                session.to_str().unwrap(),
                "--settings",
                &settings,
            ],
            true,
            move |screen| {
                let start = if sent {
                    terminal_prompt(screen, ready_after)?
                } else {
                    0
                };
                let ready = terminal_prompt(&screen[start..], "Enter send")?;
                let response = if sent {
                    "/exit\r".into()
                } else {
                    sent = true;
                    format!("{prompt}\r")
                };
                Some((start + ready, response))
            },
        );
        let (_, screen) = text(&output);
        assert_eq!(output.status.success(), !first_allowed, "{screen}");
        let read_hook = |name| {
            serde_json::from_slice::<Value>(&std::fs::read(workspace.path(name)).unwrap()).unwrap()
        };
        let submitted = read_hook("submitted.json");
        assert_eq!(submitted["prompt"], prompt);
        let first = read_hook("stack-first.json");
        assert_eq!(first["command_args"], "shared");
        assert_eq!(first["prompt"], "/stack-first shared");
        assert_eq!(first["prompt_id"], submitted["prompt_id"]);
        assert_eq!(
            workspace.path("stack-first-shared").exists(),
            first_allowed,
            "{screen}"
        );
        assert_eq!(
            workspace.path("stack-second.json").exists(),
            first_allowed,
            "{screen}"
        );
        if first_allowed {
            let second = read_hook("stack-second.json");
            assert_eq!(second["command_args"], "shared");
            assert_eq!(second["prompt"], "/stack-second shared");
            assert_eq!(second["prompt_id"], submitted["prompt_id"]);
            let saved = noa_code_agent::Session::read(&session).unwrap();
            let turn = saved.task_inputs.last().unwrap().as_ref().unwrap();
            let expected = if blocked.is_none() { "xhigh" } else { "high" };
            assert_eq!(turn.turn_effort.as_deref(), Some(expected));
        }
        assert_eq!(
            workspace.path("stack-second-shared").exists(),
            blocked.is_none(),
            "{screen}"
        );
        if blocked == Some("stack-second") {
            assert!(
                screen.contains("Stacked skill /stack-second blocked by UserPromptExpansion hook"),
                "{screen}"
            );
        }
    }
}

#[test]
fn sdk_skill_once_hooks_retry_unsuccessful_runs_and_rearm_on_skill_invocation() {
    let workspace = Workspace::new();
    for (name, text) in [
        (
            "register-guard",
            concat!(
                "---\ndescription: Fixture guard\nhooks:\n",
                "  UserPromptExpansion:\n    - matcher: '^verify-guard$'\n      hooks:\n",
                "        - type: command\n          command: /bin/sh ./once-guard.sh\n",
                "          once: true\n---\nFixture installed.\n",
            ),
        ),
        (
            "verify-guard",
            "---\ndescription: Fixture target\n---\nVerify the fixture.\n",
        ),
    ] {
        let directory = workspace.path(".claude/skills").join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("SKILL.md"), text).unwrap();
    }
    std::fs::write(
        workspace.path("once-guard.sh"),
        r#"echo run >> once-runs
case "$(wc -l < once-runs | tr -d '[:space:]')" in
    1) printf 'fixture exit two' >&2; exit 2 ;;
    2) printf '%s' '{"decision":"block","reason":"fixture JSON block"}' ;;
    3) printf '%s' '{"hookSpecificOutput":{"hookEventName":"NotAnEvent"}}' ;;
esac
"#,
    )
    .unwrap();
    let count = || {
        std::fs::read_to_string(workspace.path("once-runs")).map_or(0, |data| data.lines().count())
    };
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &["--permission-mode", "default"],
        &[("ANTHROPIC_BASE_URL", "invalid fixture endpoint")],
    );
    let send = |stream: &mut PrintStream, prompt: &str| {
        stream.send(json!({"type":"user","message":{"role":"user","content":prompt}}));
        stream.until("result")
    };
    assert_eq!(send(&mut stream, "/register-guard")["is_error"], true);
    assert_eq!(count(), 0);
    for reason in ["fixture exit two", "fixture JSON block"] {
        assert_eq!(
            send(&mut stream, "/verify-guard")["result"],
            format!("UserPromptExpansion operation blocked by hook:\n{reason}")
        );
    }
    assert_eq!(count(), 2);
    for expected_count in [3, 4, 4] {
        assert_eq!(send(&mut stream, "/verify-guard")["is_error"], true);
        assert_eq!(count(), expected_count);
    }
    assert_eq!(send(&mut stream, "/register-guard")["is_error"], true);
    for _ in 0..2 {
        assert_eq!(send(&mut stream, "/verify-guard")["is_error"], true);
        assert_eq!(count(), 5);
    }
    assert_eq!(send(&mut stream, "/context")["is_error"], false);
    stream.finish();
}

#[test]
fn sdk_skill_frontmatter_hooks_run_after_invocation_and_reset_with_the_conversation() {
    let workspace = Workspace::new();
    for (name, skill) in [
        (
            "install-guard",
            concat!(
                "---\n",
                "description: Fixture guard\n",
                "hooks:\n",
                "  UserPromptExpansion:\n",
                "    - matcher: '^verify-fixture$'\n",
                "      hooks:\n",
                "        - type: command\n",
                "          command: |-\n",
                "            printf '%s' 'fixture # guard' > guard-ran\n",
                "            printf 'fixture guarded' >&2\n",
                "            exit 2\n",
                "---\n",
                "Fixture installed.\n",
            ),
        ),
        (
            "verify-fixture",
            concat!(
                "---\n",
                "description: Fixture target\n",
                "allowed-tools: Bash(touch fixture-verified)\n",
                "---\n",
                "!`touch fixture-verified`\n",
            ),
        ),
    ] {
        let folder = workspace.path(".claude/skills").join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("SKILL.md"), skill).unwrap();
    }
    let marker = workspace.path("fixture-verified");
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &["--permission-mode", "default"],
        &[("ANTHROPIC_BASE_URL", "invalid fixture endpoint")],
    );
    let send = |stream: &mut PrintStream, prompt: &str| {
        stream.send(json!({"type":"user","message":{"role":"user","content":prompt}}));
        stream.until("result")
    };
    assert_eq!(send(&mut stream, "/verify-fixture")["is_error"], true);
    assert!(marker.exists());
    assert!(!workspace.path("guard-ran").exists());
    std::fs::remove_file(&marker).unwrap();
    assert_eq!(send(&mut stream, "/install-guard")["is_error"], true);
    assert_eq!(
        send(&mut stream, "/verify-fixture")["result"],
        "UserPromptExpansion operation blocked by hook:\nfixture guarded"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("guard-ran")).unwrap(),
        "fixture # guard"
    );
    assert!(!marker.exists());
    assert_eq!(send(&mut stream, "/clear")["is_error"], false);
    assert_eq!(send(&mut stream, "/verify-fixture")["is_error"], true);
    assert!(marker.exists());
    assert_eq!(send(&mut stream, "/context")["is_error"], false);
    stream.finish();
}

#[test]
fn command_prompt_expansion_matches_a_direct_skill_before_the_model() {
    let workspace = Workspace::new();
    let skill = workspace.path(".claude/skills/audit-docs");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: Review code\n---\nReview $ARGUMENTS.\n",
    )
    .unwrap();
    let settings = json!({"hooks":{
        "UserPromptSubmit":[{"hooks":[{"type":"command","command":"cat > submitted.json"}]}],
        "UserPromptExpansion":[
            {"matcher":"^audit-docs$","hooks":[{"type":"command","command":"cat > expansion.json; printf 'review paused' >&2; exit 2"}]},
            {"matcher":"deploy","hooks":[{"type":"command","command":"touch unmatched"}]}
        ]
    }});
    let prompt = "/audit-docs src lib";
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--output-format",
            "json",
            "--settings",
            &settings.to_string(),
            prompt,
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["num_turns"], 0);
    assert_eq!(
        result["result"],
        "UserPromptExpansion operation blocked by hook:\nreview paused"
    );
    let read = |name| {
        serde_json::from_slice::<Value>(&std::fs::read(workspace.path(name)).unwrap()).unwrap()
    };
    let submit = read("submitted.json");
    let expansion = read("expansion.json");
    assert_eq!(expansion["hook_event_name"], "UserPromptExpansion");
    assert_eq!(expansion["session_id"], submit["session_id"]);
    assert_eq!(expansion["prompt_id"], submit["prompt_id"]);
    assert_eq!(expansion["prompt"], prompt);
    assert_eq!(expansion["expansion_type"], "slash_command");
    assert_eq!(expansion["command_name"], "audit-docs");
    assert_eq!(expansion["command_args"], "src lib");
    assert_eq!(expansion["command_source"], "projectSettings");
    assert!(!workspace.path("unmatched").exists());
}

#[test]
fn command_prompt_expansion_blocks_mcp_aliases_without_requesting_the_prompt() {
    let workspace = Workspace::new();
    let server = workspace.path("server.sh");
    let get = workspace.path("prompt-requested");
    let fixture = MCP_PROMPT_FIXTURE.replace(
        "while IFS= read -r request; do",
        "while IFS= read -r request; do\n    case \"$request\" in *'\"method\":\"prompts/get\"'*) touch \"$1\" ;; esac",
    );
    std::fs::write(&server, fixture).unwrap();
    let config = json!({"mcpServers":{"example":{"command":"sh","args":[server,get]}}}).to_string();
    let settings = json!({"hooks":{"UserPromptExpansion":[{"matcher":"^example:check\\.docs$","hooks":[{
        "type":"command","command":"cat > expansion.json; printf 'MCP invocation blocked' >&2; exit 2"
    }]}]}}).to_string();
    for prompt in [
        "/example:check.docs guide.md links",
        "/mcp__example__check.docs guide.md links",
    ] {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "-p",
                "--output-format",
                "json",
                "--mcp-config",
                &config,
                "--strict-mcp-config",
                "--settings",
                &settings,
                prompt,
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["num_turns"], 0);
        assert_eq!(
            result["result"],
            "UserPromptExpansion operation blocked by hook:\nMCP invocation blocked"
        );
        let input: Value =
            serde_json::from_slice(&std::fs::read(workspace.path("expansion.json")).unwrap())
                .unwrap();
        assert_eq!(input["prompt"], prompt);
        assert_eq!(input["expansion_type"], "mcp_prompt");
        assert_eq!(input["command_name"], "example:check.docs");
        assert_eq!(input["command_args"], "guide.md links");
        assert!(!get.exists());
    }
}

#[test]
fn sdk_prompt_hooks_block_before_the_model_and_keep_the_stream_usable() {
    let workspace = Workspace::new();
    let mut child = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--replay-user-messages",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            send.send(serde_json::from_str::<Value>(&line.unwrap()).unwrap())
                .unwrap();
        }
    });
    let mut send = |frame: Value| writeln!(input, "{frame}").unwrap();
    let read_until = |condition: &dyn Fn(&Value) -> bool| {
        loop {
            let event = receive.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_ne!(event["type"], "assistant", "{event}");
            assert_ne!(event["isReplay"], true, "{event}");
            if condition(&event) {
                break event;
            }
        }
    };

    send(json!({
        "type":"control_request","request_id":"init","request":{
            "subtype":"initialize","hooks":{"UserPromptSubmit":[{
                "matcher":"only-tool", "hookCallbackIds":["guard"], "timeout":1, "onFailure":"block"
            }]}
        }
    }));
    let init = read_until(&|event| event["response"]["request_id"] == "init");
    assert_eq!(init["response"]["subtype"], "success", "{init}");
    assert_eq!(init["response"]["response"]["hooks_applied"], true);
    assert_eq!(
        init["response"]["response"]["hook_on_failure_supported"],
        true
    );

    let start = |send: &mut dyn FnMut(Value), text: &str| {
        send(json!({"type":"user","message":{"role":"user","content":text}}));
        let call = read_until(&|event| event["type"] == "control_request");
        let request = &call["request"];
        assert_eq!(request["subtype"], "hook_callback", "{call}");
        assert_eq!(request["callback_id"], "guard");
        assert_eq!(request["input"]["hook_event_name"], "UserPromptSubmit");
        assert_eq!(request["input"]["prompt"], text);
        assert_eq!(request["input"]["permission_mode"], "default");
        assert_eq!(
            request["input"]["cwd"].as_str().unwrap(),
            workspace.0.to_str().unwrap()
        );
        assert!(request["input"]["session_id"].as_str().is_some());
        assert!(request["input"]["prompt_id"].as_str().is_some());
        assert!(request["tool_use_id"].as_str().is_some());
        call["request_id"].clone()
    };
    let call = start(&mut send, "deadline prompt");
    let cancel = read_until(&|event| event["type"] == "control_cancel_request");
    assert_eq!(cancel["request_id"], call);
    let notice = read_until(&|event| event["subtype"] == "informational");
    assert_eq!(
        notice["prompt_submit_outcome"],
        json!({"kind":"no_verdict","prompt_kept":false,"no_verdict_kind":"callback_timed_out"})
    );
    let result = read_until(&|event| event["type"] == "result");
    assert_eq!(result["num_turns"], 0);
    assert_eq!(result["subtype"], "success");

    let call = start(&mut send, "interrupted prompt");
    send(
        json!({"type":"control_request","request_id":"interrupt","request":{"subtype":"interrupt"}}),
    );
    let cancel = read_until(&|event| event["type"] == "control_cancel_request");
    assert_eq!(cancel["request_id"], call);
    let result = read_until(&|event| event["type"] == "result");
    assert_eq!(result["terminal_reason"], "aborted_streaming");
    assert_eq!(result["num_turns"], 0);
    send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":call,"response":{}
    }}));

    let call = start(&mut send, "host error prompt");
    send(json!({"type":"control_response","response":{
        "subtype":"error","request_id":call,"error":"private host error"
    }}));
    let result = read_until(&|event| event["type"] == "result");
    assert_eq!(result["num_turns"], 0);
    let explanation = result["result"].as_str().unwrap();
    assert!(explanation.contains("onFailure"));
    assert!(!explanation.contains("private host error"));

    let call = start(&mut send, "next prompt");
    send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":call,"response":{"decision":"block","reason":"test guard"}
    }}));
    let notice = read_until(&|event| event["subtype"] == "informational");
    assert_eq!(
        notice["prompt_submit_outcome"],
        json!({"kind":"blocked_by_hook","prompt_kept":false,"reason":"test guard"})
    );
    let result = read_until(&|event| event["type"] == "result");
    assert_eq!(result["num_turns"], 0);
    assert!(result["result"].as_str().unwrap().contains("test guard"));
    drop(input);
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
}
