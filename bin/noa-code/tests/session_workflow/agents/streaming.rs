use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::sse_reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn print_subagent_stream_attributes_nested_tools_and_forwards_text_when_enabled() {
    for (flag, environment) in [(false, false), (true, false), (false, true)] {
        let workspace = Workspace::new();
        std::fs::write(workspace.path("note.txt"), "File to review.").unwrap();
        let definitions = json!({
            "coordinator":{"description":"Coordinate a review","prompt":"Coordinate.","tools":["Agent","Read"]},
            "reviewer":{"description":"Review a file","prompt":"Review.","tools":["Read"]}
        });
        let reviewed = sse_reply(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":13}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Review reasoning."}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"fixture-signature"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":"Reviewed."}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ]);
        let server = FakeAnthropic::serving(vec![
            tool_batch([(
                "outer",
                "Agent",
                json!({
                    "description":"Coordinate","prompt":"Coordinate the review","subagent_type":"coordinator"
                }),
            )]),
            tool_batch([(
                "inner",
                "Agent",
                json!({
                    "description":"Review","prompt":"Review the file","subagent_type":"reviewer"
                }),
            )]),
            tool_batch([("file", "read", json!({"path":"note.txt"}))]),
            reviewed,
            reply("Coordinated.", "end_turn"),
            reply("Complete.", "end_turn"),
        ]);
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH", "3")
            .env_remove("CLAUDE_CODE_FORWARD_SUBAGENT_TEXT")
            .args([
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--agents",
                &definitions.to_string(),
                "--tools=Agent,Read",
            ]);
        if flag {
            command.arg("--forward-subagent-text");
        }
        if environment {
            command.env("CLAUDE_CODE_FORWARD_SUBAGENT_TEXT", "true");
        }
        let output = command
            .arg("Review the changes.")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let events: Vec<Value> = text(&output)
            .0
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let position = |parent: Value, kind: &str, field: &str, value: &str| {
            events.iter().position(|event| {
                event["parent_tool_use_id"] == parent
                    && event["message"]["content"]
                        .as_array()
                        .is_some_and(|blocks| {
                            blocks
                                .iter()
                                .any(|block| block["type"] == kind && block[field] == value)
                        })
            })
        };
        let root = position(Value::Null, "tool_use", "id", "outer").unwrap();
        let outer = position(json!("outer"), "text", "text", "Coordinate the review").unwrap();
        let inner_call = position(json!("outer"), "tool_use", "id", "inner").unwrap();
        let inner = position(json!("inner"), "text", "text", "Review the file").unwrap();
        let read = position(json!("inner"), "tool_use", "id", "file").unwrap();
        let result = position(json!("inner"), "tool_result", "tool_use_id", "file").unwrap();
        assert!(
            root < outer
                && outer < inner_call
                && inner_call < inner
                && inner < read
                && read < result
        );
        assert_eq!(events[root]["session_id"], events[inner]["session_id"]);
        assert_ne!(events[outer]["agent_id"], events[inner]["agent_id"]);
        assert_eq!(events[inner]["agent_id"], events[result]["agent_id"]);
        assert_eq!(
            position(json!("inner"), "text", "text", "Reviewed.").is_some(),
            flag || environment
        );
        assert_eq!(
            position(json!("inner"), "thinking", "signature", "fixture-signature").is_some(),
            flag || environment
        );
        assert!(events.iter().all(|event| {
            event["type"] != "stream_event" || event["parent_tool_use_id"].is_null()
        }));
        assert_eq!(events.last().unwrap()["result"], "Complete.");
    }
}

#[test]
fn print_subagent_stream_keeps_launch_attribution_on_resume() {
    for persistent in [false, true] {
        let workspace = Workspace::new();
        let session = workspace.path("parent.jsonl");
        std::fs::write(workspace.path("note.txt"), "Follow-up evidence.").unwrap();
        let agents = json!({
            "reviewer":{"description":"Review a file","prompt":"Review.","tools":["Read"]}
        })
        .to_string();
        let mut replies = vec![
            tool_batch([(
                "launch",
                "Agent",
                json!({"description":"Review","prompt":"Start the review","subagent_type":"reviewer","name":"reviewer-one"}),
            )]),
            reply("Initial child response.", "end_turn"),
        ];
        if persistent {
            replies.push(reply("Review started.", "end_turn"));
        }
        replies.extend([
            tool_batch([(
                "resume",
                "SendMessage",
                json!({"to":"reviewer-one","message":"Read the follow-up file."}),
            )]),
            tool_batch([("followup-read", "read", json!({"path":"note.txt"}))]),
            reply("Resumed child response.", "end_turn"),
            reply("Finished.", "end_turn"),
        ]);
        let server = FakeAnthropic::serving(replies);
        let command = || {
            let mut command = noa_code_command(Some(&server), None);
            command
                .current_dir(&workspace.0)
                .env("XDG_STATE_HOME", &workspace.0)
                .env_remove("CLAUDE_CODE_FORWARD_SUBAGENT_TEXT")
                .args(["-p", "--model", "sonnet", "--tools=Agent,SendMessage,Read"])
                .stdin(Stdio::null());
            command
        };
        let mut stream = command();
        stream.args(["--output-format", "stream-json", "--verbose"]);
        let saved_id = if persistent {
            let first = command()
                .args(["--session", session.to_str().unwrap(), "--agents", &agents])
                .arg("Start a review.")
                .output()
                .unwrap();
            assert!(first.status.success(), "{}", text(&first).1);
            let directory = std::fs::read_dir(workspace.path("noa-code/subagents"))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let child = std::fs::read_dir(directory)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "jsonl")
                })
                .unwrap();
            stream.args([
                "--resume",
                session.to_str().unwrap(),
                "--forward-subagent-text",
            ]);
            Some(
                child
                    .file_stem()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .strip_prefix("agent-")
                    .unwrap()
                    .to_owned(),
            )
        } else {
            stream.args(["--no-session-persistence", "--agents", &agents]);
            None
        };
        let output = stream.arg("Continue the review.").output().unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let events: Vec<Value> = text(&output)
            .0
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let event_with = |field: &str, value: &str| {
            events.iter().find(|event| {
                event["message"]["content"]
                    .as_array()
                    .is_some_and(|blocks| blocks.iter().any(|block| block[field] == value))
            })
        };
        let send = event_with("id", "resume").unwrap();
        assert!(send["parent_tool_use_id"].is_null());
        let read = event_with("id", "followup-read").expect("resumed subagent tool use");
        let result = event_with("tool_use_id", "followup-read").unwrap();
        assert_eq!(read["parent_tool_use_id"], "launch");
        assert_eq!(result["parent_tool_use_id"], "launch");
        let agent_id = match saved_id {
            Some(id) => json!(id),
            None => event_with("text", "Start the review").unwrap()["agent_id"].clone(),
        };
        assert!(agent_id.is_string());
        assert_eq!(read["agent_id"], agent_id);
        assert_eq!(result["agent_id"], agent_id);
        assert!(event_with("text", "Initial child response.").is_none());
        let resumed = event_with("text", "Resumed child response.");
        assert_eq!(resumed.is_some(), persistent);
        if let Some(resumed) = resumed {
            assert_eq!(resumed["agent_id"], agent_id);
            assert_eq!(resumed["parent_tool_use_id"], "launch");
        }
        assert_eq!(events.last().unwrap()["result"], "Finished.");
    }
}

#[test]
fn print_subagent_stream_attributes_forked_skill_to_model_call_or_slash_command() {
    for slash in [false, true] {
        let workspace = Workspace::new();
        let skill = workspace.path(".claude/skills/stream-check/SKILL.md");
        std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
        std::fs::write(
            &skill,
            "---\ncontext: fork\n---\nInspect the skill fixture.\n",
        )
        .unwrap();
        let mut responses = Vec::new();
        if !slash {
            responses.push(tool_batch([(
                "skill-call",
                "Skill",
                json!({"skill":"stream-check"}),
            )]));
        }
        responses.extend([
            reply("Skill result.", "end_turn"),
            reply("Complete.", "end_turn"),
        ]);
        let server = FakeAnthropic::serving(responses);
        let flags = [
            "--forward-subagent-text",
            "--trust-project-instructions",
            "--tools=Agent,Skill,Read",
        ];
        let events = if slash {
            let output = noa_code_command(Some(&server), None)
                .current_dir(&workspace.0)
                .env("XDG_STATE_HOME", &workspace.0)
                .args(["-p", "--output-format", "stream-json", "--verbose"])
                .args(flags)
                .arg("/stream-check")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", text(&output).1);
            text(&output)
                .0
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>()
        } else {
            let mut stream = PrintStream::start_with(&workspace, &server, &flags);
            stream.send(
                json!({"type":"user","message":{"role":"user","content":"Invoke the skill."}}),
            );
            let mut events = Vec::new();
            loop {
                let event = stream.event();
                let finished = event["type"] == "result";
                events.push(event);
                if finished {
                    break;
                }
            }
            stream.finish();
            events
        };
        let nested: Vec<_> = events
            .iter()
            .filter(|event| event["parent_tool_use_id"].is_string())
            .collect();
        assert_eq!(nested.len(), 2, "{nested:?}");
        assert_eq!(events[0]["subtype"], "init");
        let parent = nested[0]["parent_tool_use_id"].as_str().unwrap();
        if slash {
            assert!(parent.starts_with("forked-command-"), "{parent}");
        } else {
            assert_eq!(parent, "skill-call");
        }
        assert_eq!(nested[1]["parent_tool_use_id"], parent);
        assert_eq!(nested[0]["type"], "user");
        assert!(
            nested[0]["message"]["content"]
                .to_string()
                .contains("Inspect the skill fixture.")
        );
        assert_eq!(nested[1]["type"], "assistant");
        assert_eq!(nested[1]["message"]["content"][0]["text"], "Skill result.");
        assert_eq!(events.last().unwrap()["result"], "Complete.");
    }
}
