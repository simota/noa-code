use crate::support::cli::noa_code;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::replies::bash_batch;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn invalid_cli_json_schema_reports_an_error_before_opening_a_provider() {
    let out = noa_code(
        None,
        &["-p", "--json-schema", r#"{"type":"wrong"}"#, "message"],
        "",
    );
    assert!(!out.status.success());
    assert!(
        text(&out)
            .1
            .contains("--json-schema is not a valid JSON Schema")
    );
}

#[test]
fn disabling_slash_commands_sends_them_as_text_and_hides_project_skills() {
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let skill = workspace.path(".claude/skills/check");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "Hidden skill body").unwrap();
    std::fs::write(workspace.path("AGENTS.md"), "Project guide").unwrap();
    let server = FakeAnthropic::answering(&["literal clear", "literal exit", "literal skill"]);
    let print = noa_code(
        Some(&server),
        &["-p", "--cwd", cwd, "--disable-slash-commands", "/clear"],
        "",
    );
    assert!(print.status.success(), "{}", text(&print).1);
    assert_eq!(text(&print).0, "literal clear\n");
    let repl = noa_code(
        Some(&server),
        &["--plain", "--cwd", cwd, "--disable-slash-commands"],
        "/exit\n/check 42\n",
    );
    assert!(repl.status.success(), "{}", text(&repl).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    for (request, prompt) in requests.iter().zip(["/clear", "/exit", "/check 42"]) {
        assert!(user_texts(request).last().unwrap().ends_with(prompt));
        let context = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "project_context")
            .unwrap();
        let description = context["description"].as_str().unwrap();
        assert!(description.contains("AGENTS.md"));
        assert!(!description.contains("skill:check"));
    }
}

#[test]
fn streamed_images_keep_their_order_and_survive_session_resume() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["Mixed input.", "Image only.", "Resumed."]);
    let image = json!({
        "type": "image",
        "source": {
            "type": "base64",
            "media_type": "image/gif",
            "data": "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7",
        },
    });
    let mut stream = PrintStream::start(&workspace, &server);
    let content = json!([{"type":"text","text":"before"}, image, {"type":"text","text":"after"}]);
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440000",
        content.clone(),
    ));
    let ack = stream.until("user");
    assert_eq!(ack["isReplay"], true);
    assert_eq!(ack["message"]["content"], content);
    let first = stream.until("result");
    assert_eq!(first["result"], "Mixed input.");
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440001",
        json!([image]),
    ));
    assert_eq!(stream.until("result")["result"], "Image only.");
    stream.finish();

    let id = first["session_id"].as_str().unwrap();
    let resumed = noa_code_in_state(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "-r",
            id,
            "follow-up",
        ],
        "",
        None,
        Some(&workspace.0),
    );
    assert!(resumed.status.success(), "{}", text(&resumed).1);
    let requests = server.requests();
    let mixed = &requests[0]["messages"][0]["content"];
    assert!(mixed[0]["text"].as_str().unwrap().ends_with("\n\nbefore"));
    assert_eq!(mixed[1], image);
    assert_eq!(mixed[2]["text"], "after");
    assert_eq!(requests[2]["messages"][0]["content"], *mixed);
    assert_eq!(requests[2]["messages"][2]["content"], json!([image]));
    let journal = workspace.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let exported = noa_code(None, &["export", journal.to_str().unwrap()], "");
    assert!(exported.status.success(), "{}", text(&exported).1);
    let markdown = text(&exported).0;
    assert_eq!(markdown.matches("## Task ").count(), 3);
    assert_eq!(
        markdown.matches("_Image attachment (image/gif)._").count(),
        2
    );
    assert!(!markdown.contains(image["source"]["data"].as_str().unwrap()));
}

#[test]
fn print_json_emits_a_result_when_the_provider_rejects_the_request() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        "HTTP/1.1 400 Bad Request\r\ncontent-length: 7\r\nconnection: close\r\n\r\ninvalid".into(),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--output-format",
            "json",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "task",
        ],
        "",
    );
    let (stdout, stderr) = text(&output);
    assert!(!output.status.success(), "{stdout}");
    assert!(stderr.contains("HTTP 400"), "{stderr}");
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(result["type"], "result");
    assert_eq!(result["terminal_reason"], "api_error");
    assert_eq!(result["is_error"], true);
    assert!(result["result"].as_str().unwrap().contains("HTTP 400"));
}

#[test]
fn tools_and_disallowed_tools_control_the_request_and_tool_execution() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        bash_batch(&[("denied", "printf unexpected > denied.txt")]),
        reply("Done.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "task",
            "--tools",
            "Read,Bash",
            "Grep",
            "--disallowed-tools",
            "Bash",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests[0]["tools"].as_array().unwrap().len(), 2);
    assert_eq!(requests[0]["tools"][0]["name"], "grep");
    assert_eq!(requests[0]["tools"][1]["name"], "read");
    let response = &requests[1]["messages"][2]["content"][0];
    assert_eq!(response["tool_use_id"], "denied");
    assert_eq!(response["is_error"], true);
    assert_eq!(response["content"], "unknown tool: bash");
    assert!(!workspace.path("denied.txt").exists());
}

#[test]
fn an_explicit_empty_toolset_sends_no_tools_and_runs_no_project_commands() {
    let workspace = Workspace::with_noa_check("#!/bin/sh\nprintf ran > verify-marker\n");
    let server = FakeAnthropic::answering(&["Done."]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--explore-provider",
            "openai",
            "--tools=",
            "--",
            "task",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["tools"], json!([]));
    assert!(
        !requests[0]["system"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Use the verify tool")
    );
    assert!(!workspace.path("verify-marker").exists());
}

#[test]
fn noa_binary_without_a_surface_uses_the_inline_explorer() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("worker", "explore", json!({"tasks":["Inspect parser"]}))]),
        reply("Inline result.", "end_turn"),
        reply("Main finished.", "end_turn"),
    ]);
    let output = crate::support::cli::noa_code_command(Some(&server), None)
        .env("NOA_BIN", "/bin/false")
        .env("XDG_CONFIG_HOME", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .current_dir(&workspace.0)
        .args(["exec", "--permissions", "full", "check"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[2].to_string().contains("Inline result."));
}

#[test]
fn noa_board_keeps_explorer_results_after_cleanup() {
    let workspace = Workspace::new();
    let ctl = workspace.path("noa");
    noa_code_tools::subprocess::write_executable(
        &ctl,
        r#"#!/bin/sh
set -eu
test "$1" = +ctl
shift
case "$1" in
  spawn)
    case "$3" in
      *-0) pane=17 ;;
      *-1) pane=18 ;;
      *-2) pane=19 ;;
    esac
    while [ "$1" != -- ]; do shift; done
    shift
    NOA_RESULT="$FIXTURE/result-$pane" "$@" </dev/null >"$FIXTURE/log-$pane" 2>&1 &
    printf '{"paneId":"%s"}\n' "$pane" ;;
  wait)
    for n in $(seq 1 200); do
      if [ -s "$FIXTURE/result-$2" ]; then
        if [ "$2" = 18 ]; then
          echo '{"paneId":"18","reason":"exit","exitCode":3}'
        else
          printf '{"paneId":"%s","reason":"finished"}\n' "$2"
        fi
        exit 0
      fi
      sleep 0.05
    done
    exit 1 ;;
  result)
    case "$2" in
      17) cat "$FIXTURE/result-17" ;;
      18) echo "Index unavailable" ;;
      19) echo "Local fallback" ;;
    esac ;;
  timeline)
    test "$2" = post
    test "$3" = --file
    if grep -q pane-19 "$4"; then exit 3; fi
    if grep -q pane-18 "$4"; then pane=18; else pane=17; fi
    cp "$4" "$FIXTURE/post-$pane" ;;
  close)
    test "$2" = 19 || test -s "$FIXTURE/post-$2"
    touch "$FIXTURE/closed-$2" ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "worker",
            "explore",
            json!({"tasks":["Inspect parser", "Inspect index", "Inspect fallback"]}),
        )]),
        reply("Parser found.", "end_turn"),
        reply("Parser found.", "end_turn"),
        reply("Parser found.", "end_turn"),
        reply("Main finished.", "end_turn"),
    ]);
    let output = crate::support::cli::noa_code_command(Some(&server), None)
        .env("NOA_BIN", &ctl)
        .env("NOA_SURFACE_ID", "12")
        .env("FIXTURE", &workspace.0)
        .env("XDG_CONFIG_HOME", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .current_dir(&workspace.0)
        .args(["exec", "--permissions", "full", "check"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    for pane in [17, 18, 19] {
        assert!(
            workspace.path(&format!("closed-{pane}")).exists(),
            "{:?}",
            text(&output)
        );
    }
    let post: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("post-17")).unwrap()).unwrap();
    assert!(post["title"].as_str().unwrap().contains("Inspect parser"));
    assert_eq!(post["outcome"], "succeeded", "{post}");
    assert_eq!(post["summary"], "Parser found.");
    let failed: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("post-18")).unwrap()).unwrap();
    assert!(failed["title"].as_str().unwrap().contains("Inspect index"));
    assert_eq!(failed["outcome"], "failed");
    assert!(failed["summary"].as_str().unwrap().contains("exit (3)"));
    assert!(
        failed["bodyMarkdown"]
            .as_str()
            .unwrap()
            .contains("Index unavailable")
    );
    assert!(text(&output).1.contains("timeline unavailable"));
    let returned = server.requests()[4].to_string();
    for detail in ["Parser found.", "Index unavailable", "Local fallback"] {
        assert!(returned.contains(detail));
    }
}

#[test]
fn the_inline_explorer_inherits_the_selected_read_tools() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "worker",
            "explore",
            json!({"tasks":["Read about the fixture"]}),
        )]),
        reply("Explorer finished.", "end_turn"),
        reply("Main agent finished.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "task",
            "--tools",
            "Agent,Read,Glob",
            "--disallowedTools",
            "Read",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(requests[1]["tools"][0]["name"], "glob");
}
