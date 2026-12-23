use crate::support::cli::noa_code;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::reply_with_usage;
use crate::support::replies::sse_reply;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const ADVISOR_USAGE_MODEL: &str = "claude-opus-5-5-20261101";

fn advisor_usage_fixture() -> [Value; 2] {
    let opening = json!({
        "input_tokens":10,"output_tokens":0,
        "iterations":[
            {"type":"advisor_message","model":ADVISOR_USAGE_MODEL,"input_tokens":1000,"output_tokens":400,
             "cache_read_input_tokens":1000,"cache_creation_input_tokens":200}
        ]
    });
    let mut completed = opening.clone();
    completed["output_tokens"] = json!(20);
    completed["iterations"].as_array_mut().unwrap().extend([
        json!({"type":"message","input_tokens":10,"output_tokens":20}),
        json!({"type":"advisor_message","model":ADVISOR_USAGE_MODEL,"input_tokens":500,"output_tokens":200,
               "cache_read_input_tokens":0,"cache_creation_input_tokens":0}),
    ]);
    [opening, completed]
}

#[test]
fn print_advisor_usage_is_charged_once_at_advisor_rates_and_survives_resume() {
    let workspace = Workspace::new();
    let session = workspace.path("advisor.jsonl");
    let [opening, completed] = advisor_usage_fixture();
    let server = FakeAnthropic::serving(vec![sse_reply(&[
        json!({"type":"message_start","message":{"usage":opening}}),
        json!({"type":"content_block_start","index":0,"content_block":{
            "type":"text","text":"Reviewed."
        }}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":completed}),
        json!({"type":"message_stop"}),
    ])]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--output-format",
            "json",
            "--model",
            "sonnet",
            "--advisor",
            "opus",
            "--session",
            session.to_str().unwrap(),
            "Review",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["usage"]["input_tokens"], 10);
    assert_eq!(result["usage"]["output_tokens"], 20);
    let advisor = &result["modelUsage"][ADVISOR_USAGE_MODEL];
    assert_eq!(advisor["inputTokens"], 1500);
    assert_eq!(advisor["outputTokens"], 600);
    assert_eq!(advisor["cacheReadInputTokens"], 1000);
    assert_eq!(advisor["cacheCreationInputTokens"], 200);
    assert_eq!(result["total_cost_usd"], 0.01942);
    let output = noa_code(
        Some(&server),
        &["-p", "--resume", session.to_str().unwrap(), "/usage"],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(
        text(&output).0.contains("Estimated cost:        $0.0194"),
        "{}",
        text(&output).0
    );
    assert!(
        text(&output).0.contains("Advisor consultations:  2"),
        "{}",
        text(&output).0
    );
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn print_advisor_usage_stops_continuation_at_the_budget_limit() {
    let [_, usage] = advisor_usage_fixture();
    let server = FakeAnthropic::serving(vec![
        reply_with_usage("Review underway.", "compaction", usage),
        reply("An over-budget response.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--no-session-persistence",
            "--output-format",
            "json",
            "--model",
            "sonnet",
            "--advisor",
            "opus",
            "--max-budget-usd",
            "0.005",
            "Review",
        ],
        "",
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["subtype"], "error_max_budget_usd");
    assert_eq!(result["total_cost_usd"], 0.01942);
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn terminal_advisor_shows_progress_and_keeps_guidance_in_the_transcript() {
    let workspace = Workspace::new();
    let state = Workspace::new();
    let release = workspace.path("advisor-complete");
    let wait_for_release = release.clone();
    let call = |index, id| {
        json!({"type":"content_block_start","index":index,"content_block":{
            "type":"server_tool_use","name":"advisor","id":id,"input":{}
        }})
    };
    let advisor_result = |index, id, content| {
        json!({"type":"content_block_start","index":index,"content_block":{
            "type":"advisor_tool_result","tool_use_id":id,"content":content
        }})
    };
    let server = FakeAnthropic::serving_with(
        vec![
            sse_reply(&[
                call(0, "srvtoolu_review"),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"pause_turn"}}),
                json!({"type":"message_stop"}),
            ]),
            sse_reply(&[
                advisor_result(
                    0,
                    "srvtoolu_review",
                    json!({
                        "type":"advisor_result","text":"Readable advisor guidance fixture."
                    }),
                ),
                call(1, "srvtoolu_redacted"),
                json!({"type":"content_block_stop","index":1}),
                advisor_result(
                    2,
                    "srvtoolu_redacted",
                    json!({
                        "type":"advisor_redacted_result","encrypted_content":"encrypted_advisor_fixture"
                    }),
                ),
                call(3, "srvtoolu_decline"),
                json!({"type":"content_block_stop","index":3}),
                advisor_result(
                    4,
                    "srvtoolu_decline",
                    json!({
                        "type":"advisor_result","stop_reason":"refusal","text":"Advisor reason fixture."
                    }),
                ),
                call(5, "srvtoolu_error"),
                json!({"type":"content_block_stop","index":5}),
                advisor_result(
                    6,
                    "srvtoolu_error",
                    json!({
                        "type":"advisor_tool_result_error","error_code":"overloaded"
                    }),
                ),
                json!({"type":"content_block_start","index":7,"content_block":{
                    "type":"text","text":"Design review complete."
                }}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
                json!({"type":"message_stop"}),
            ]),
        ],
        move || {
            let deadline = Instant::now() + Duration::from_secs(12);
            while !wait_for_release.exists() {
                assert!(
                    Instant::now() < deadline,
                    "advisor progress was never displayed"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        },
    );
    let mut command = diff_panel_command(&workspace, &state);
    command.env("ANTHROPIC_BASE_URL", &server.base);
    let mut stage = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-4-6",
            "--advisor",
            "claude-opus-4-8",
        ],
        true,
        move |screen| {
            let (end, keys) = match stage {
                0 => (
                    terminal_prompt(screen, "Enter send")?,
                    "Review the design\r",
                ),
                1 => {
                    let end = terminal_prompt(screen, "Advising claude-opus-4-8")?;
                    std::fs::write(&release, "").unwrap();
                    (end, "")
                }
                2 => {
                    let review = terminal_prompt(screen, "Design review complete.")?;
                    let ready = review + terminal_prompt(&screen[review..], "Enter send")?;
                    assert!(
                        terminal_prompt(&screen[..ready], "Readable advisor guidance fixture.")
                            .is_none()
                    );
                    (ready, "\x0f")
                }
                3 => (
                    terminal_prompt(screen, "Readable advisor guidance fixture.")?,
                    "\x1b",
                ),
                4 => (terminal_prompt(screen, "Enter send")?, "/exit\r"),
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Advisor reviewed"), "{screen}");
    assert!(screen.contains("Advisor declined"), "{screen}");
    assert!(screen.contains("Advisor reason fixture."), "{screen}");
    assert!(
        screen.contains("Advisor unavailable (overloaded)"),
        "{screen}"
    );
    assert!(!screen.contains("encrypted_advisor_fixture"), "{screen}");
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn subagent_transcript_shows_advisor_progress_across_a_paused_reply() {
    let workspace = Workspace::new();
    let state = Workspace::new();
    let release = workspace.path("subagent-advisor-complete");
    let wait_for_release = release.clone();
    let server = FakeAnthropic::serving_with(
        vec![
            sse_reply(&[
                json!({"type":"content_block_start","index":0,"content_block":{
                    "type":"server_tool_use","name":"advisor","id":"srvtoolu_child","input":{}
                }}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"pause_turn"}}),
                json!({"type":"message_stop"}),
            ]),
            sse_reply(&[
                json!({"type":"content_block_start","index":0,"content_block":{
                    "type":"advisor_tool_result","tool_use_id":"srvtoolu_child",
                    "content":{"type":"advisor_result","text":"Child advisor guidance fixture."}
                }}),
                json!({"type":"content_block_start","index":1,"content_block":{
                    "type":"text","text":"Child review complete."
                }}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
                json!({"type":"message_stop"}),
            ]),
            reply("Parent received the report.", "end_turn"),
        ],
        move || {
            let deadline = Instant::now() + Duration::from_secs(12);
            while !wait_for_release.exists() {
                assert!(
                    Instant::now() < deadline,
                    "child progress was never displayed"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        },
    );
    let mut command = diff_panel_command(&workspace, &state);
    command.env("ANTHROPIC_BASE_URL", &server.base);
    let mut stage = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            r#"{"disableAgentView":true}"#,
            "--model",
            "claude-sonnet-4-6",
            "--advisor",
            "claude-opus-4-8",
        ],
        true,
        move |screen| {
            let (end, keys) = match stage {
                0 => (
                    terminal_prompt(screen, "Enter send")?,
                    "/fork Review the fixture.\r",
                ),
                1 => {
                    let started = terminal_prompt(screen, "Background subagent started.")?;
                    let ready = started + terminal_prompt(&screen[started..], "Enter send")?;
                    (ready, "/tasks\r")
                }
                2 => (terminal_prompt(screen, "Enter opens")?, "\r"),
                3 => {
                    let end = terminal_prompt(screen, "Advising claude-opus-4-8")?;
                    std::fs::write(&release, "").unwrap();
                    (end, "")
                }
                4 => (
                    terminal_prompt(screen, "Child advisor guidance fixture.")?,
                    "\x1b",
                ),
                5 => (terminal_prompt(screen, "Enter opens")?, "\x1b"),
                6 => (terminal_prompt(screen, "Enter send")?, "/exit\r"),
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Advisor reviewed"), "{screen}");
    let requests = server.requests();
    assert_eq!(
        requests[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["type"] == "advisor_20260301")
            .unwrap()["model"],
        "claude-opus-4-8"
    );
    assert_eq!(
        requests[1]["messages"][1]["content"][0]["id"],
        "srvtoolu_child"
    );
}
