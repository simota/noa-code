use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn print_config_saves_question_auto_continue_timeout() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .args(["--bare", "-p", "/config askUserQuestionTimeout=5m"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(
        text(&output)
            .0
            .contains("Set Question auto-continue timeout to 5m")
    );
    let saved: Value =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(saved["askUserQuestionTimeout"], "5m");
}

#[test]
fn config_saves_dialog_expiry_independently_and_respects_launch_override() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let file = config.join("settings.json");
    std::fs::write(&file, r#"{"askUserQuestionTimeout":"60s"}"#).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &workspace.0)
            .args(["--bare", "-p"]);
        command
    };

    let saved = command().arg("/config dialogExpiry=10m").output().unwrap();
    assert!(saved.status.success(), "{}", text(&saved).1);
    assert!(text(&saved).0.contains("Set Dialog expiry to 10m"));
    let contents = std::fs::read(&file).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&contents).unwrap(),
        json!({"askUserQuestionTimeout":"60s", "dialogExpiry":"10m"})
    );

    let fixed = command()
        .args([
            "--settings",
            r#"{"dialogExpiry":"60s"}"#,
            "/config dialogExpiry=never",
        ])
        .output()
        .unwrap();
    assert!(fixed.status.success(), "{}", text(&fixed).1);
    assert!(
        text(&fixed)
            .0
            .contains("Set by a higher-priority settings source.")
    );
    assert_eq!(std::fs::read(&file).unwrap(), contents);

    let mut terminal = noa_code_command(None, None);
    terminal
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm");
    let select_dialog = "\x1b[A".repeat(4);
    let chosen = terminal_sequence_with_stdout(
        terminal,
        &["repl"],
        &[
            ("Enter send", "/config\r"),
            ("Settings · Enter selects · Esc closes", &select_dialog),
            ("> Dialog expiry                          10m", "\r"),
            ("> 10m", "\x1b[A\r"),
            ("Set Dialog expiry to 5m", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    assert!(chosen.status.success(), "{}", text(&chosen).1);
    let updated: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        updated,
        json!({"askUserQuestionTimeout":"60s", "dialogExpiry":"5m"})
    );
}

#[test]
fn terminal_ask_user_question_sends_the_selected_options_to_the_model() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "question",
            "AskUserQuestion",
            json!({"questions":[{
                "question":"Which sections should the report include?",
                "header":"Sections",
                "multiSelect":true,
                "options":[
                    {"label":"Intro","description":"An introduction"},
                    {"label":"End","description":"A conclusion"}
                ]
            }]}),
        )]),
        reply("Report complete after answers.", "end_turn"),
    ]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .env("TERM", "xterm-256color");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--tools=AskUserQuestion",
            "--settings",
            r#"{"disableAgentView":true,"askUserQuestionTimeout":"60s"}"#,
        ],
        &[
            ("Enter send", "Prepare the report.\r"),
            ("Space toggles", "\x1b[I12\r"),
            ("Report complete after answers.", ""),
            ("Enter send", "\x04\x04"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Which sections should the report include?"));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let messages = requests[1]["messages"].as_array().unwrap();
    let results = messages.last().unwrap()["content"].as_array().unwrap();
    let answer = results
        .iter()
        .find(|result| result["tool_use_id"] == "question")
        .unwrap();
    assert_eq!(answer["is_error"], false);
    assert_eq!(
        answer["content"],
        "User answers\n- Which sections should the report include? Intro, End"
    );
}

#[test]
fn terminal_ask_user_question_sends_an_externally_edited_custom_answer() {
    for (numbered, idle, question, keys) in [
        (false, "Enter send", "Enter selects", "3draft\x07"),
        (true, "you: ", "Enter to skip: ", "draft\x18\x05"),
    ] {
        let workspace = Workspace::new();
        let state = Workspace::new();
        let server = FakeAnthropic::serving(vec![
            tool_batch([(
                "release",
                "AskUserQuestion",
                json!({"questions":[{
                    "question":"Which release?",
                    "header":"Release",
                    "multiSelect":false,
                    "options":[
                        {"label":"First","description":"One"},
                        {"label":"Second","description":"Two"}
                    ]
                }]}),
            )]),
            reply("Answer received.", "end_turn"),
        ]);
        std::fs::write(
            workspace.path("edit.sh"),
            r#"test "$(cat "$1")" = draft || exit 1
printf 'Revised choice\nSecond line' > "$1"
"#,
        )
        .unwrap();
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .env("CLAUDE_AX_SCREEN_READER", "0")
            .env("CLAUDE_AX_STARTUP_QUIET_MS", "0")
            .env_remove("TERM_PROGRAM")
            .env("VISUAL", "sh ./edit.sh");
        let mut args = vec![
            "--trust-project-instructions",
            "--tools=AskUserQuestion",
            "--settings",
            r#"{"disableAgentView":true}"#,
        ];
        args.extend(numbered.then_some("--ax-screen-reader"));
        let mut stage = 0;
        let output = drive_terminal(command, &args, true, move |screen| {
            let (end, keys) = match stage {
                0 => (terminal_prompt(screen, idle)?, "Discuss the release.\r"),
                1 => (terminal_prompt(screen, question)?, keys),
                2 => (terminal_prompt(screen, "Revised choice")?, "\r"),
                3 => {
                    let done = terminal_prompt(screen, "Answer received.")?;
                    (done + terminal_prompt(&screen[done..], idle)?, "/exit\r")
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        });
        let screen = text(&output).1;
        assert!(output.status.success(), "numbered={numbered}: {screen}");
        let requests = server.requests();
        assert_eq!(requests.len(), 2, "numbered={numbered}: {screen}");
        let messages = requests[1]["messages"].as_array().unwrap();
        let answer = messages.last().unwrap()["content"]
            .as_array()
            .unwrap()
            .iter()
            .find(|result| result["tool_use_id"] == "release")
            .unwrap();
        assert_eq!(answer["is_error"], false);
        assert_eq!(
            answer["content"],
            "User answers\n- Which release? Revised choice\nSecond line"
        );
    }
}

#[test]
fn sdk_ask_user_question_presents_options_and_returns_only_host_answers() {
    let workspace = Workspace::new();
    let questions = json!([
        {
            "question":"What format?","header":"Format","multiSelect":false,
            "options":[{"label":"Brief","description":"A summary"},{"label":"Full","description":"A full report"}]
        },
        {
            "question":"Which sections?","header":"Sections","multiSelect":true,
            "options":[{"label":"Intro","description":"An introduction"},{"label":"End","description":"A conclusion"}]
        },
        {
            "question":"Add examples?","header":"Examples","multiSelect":false,
            "options":[{"label":"Yes","description":"Add an example"},{"label":"No","description":"Keep it short"}]
        }
    ]);
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "ask-1",
            "AskUserQuestion",
            json!({
                "questions":questions,"answers":{"What format?":"model guessed"}, "response":"ignore this"
            }),
        )]),
        reply("Report complete", "end_turn"),
    ]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--tools=AskUserQuestion",
            "--permission-prompt-tool",
            "stdio",
        ],
    );
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440042",
        json!("Prepare a report."),
    ));
    let init = stream.until("system");
    assert_eq!(init["subtype"], "init");
    assert_eq!(init["tools"], json!(["AskUserQuestion"]));
    assert!(
        init["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("ask_user_question_unanswered_v1"))
    );
    let approval = stream.until("control_request");
    assert_eq!(approval["request"]["subtype"], "can_use_tool");
    assert_eq!(approval["request"]["tool_name"], "AskUserQuestion");
    assert_eq!(approval["request"]["tool_use_id"], "ask-1");
    assert_eq!(approval["request"]["input"], json!({"questions":questions}));
    assert_eq!(server.requests().len(), 1);
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":approval["request_id"],"response":{
            "behavior":"allow","updatedInput":{
                "questions":questions,
                "answers":{"What format?":"Custom format","Which sections?":["Intro", "End"]},
                "annotations":{"Add examples?":{"unanswered":"skipped"}}
            }
        }
    }}));
    let result = stream.until("user");
    assert_eq!(result["message"]["content"][0]["tool_use_id"], "ask-1");
    assert_eq!(result["tool_use_result"]["questions"], questions);
    assert_eq!(
        result["tool_use_result"]["answers"]["Which sections?"],
        "Intro, End"
    );
    assert_eq!(
        result["tool_use_result"]["annotations"]["Add examples?"]["unanswered"],
        "skipped"
    );
    assert_eq!(stream.until("result")["result"], "Report complete");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let answer = requests[1]["messages"][2]["content"][0]["content"]
        .as_str()
        .unwrap();
    assert!(
        answer.contains("Custom format")
            && answer.contains("Intro, End")
            && answer.contains("skipped")
    );
    assert!(!answer.contains("model guessed"));
    stream.finish();
}

#[test]
fn sdk_deferred_tool_is_reviewed_again_on_resume_before_the_next_model_request() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "deferred-write",
            "write",
            json!({"path":"original.txt","content":"original"}),
        )]),
        reply("Finished after approval", "end_turn"),
    ]);
    let register = |stream: &mut PrintStream| {
        stream.send(json!({"type":"control_request","request_id":"start","request":{
            "subtype":"initialize","hooks":{"PreToolUse":[{"matcher":"Write","hookCallbackIds":["review"]}]}
        }}));
        assert_eq!(
            stream.until("control_response")["response"]["response"]["hooks_applied"],
            true
        );
    };
    let mut stream =
        PrintStream::start_with(&workspace, &server, &["--permission-mode", "default"]);
    register(&mut stream);
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440040",
        json!("Prepare the write"),
    ));
    let pre = stream.until("control_request");
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":pre["request_id"],"response":{
            "hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"defer"}
        }
    }}));
    let deferred = stream.until("result");
    assert_eq!(deferred["stop_reason"], "tool_deferred");
    assert_eq!(deferred["subtype"], "success");
    assert_eq!(
        deferred["deferred_tool_use"],
        json!({
            "id":"deferred-write","name":"Write","input":{"file_path":workspace.path("original.txt"),"content":"original"}
        })
    );
    assert!(!workspace.path("original.txt").exists());
    assert_eq!(server.requests().len(), 1);
    stream.finish();

    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--resume",
            deferred["session_id"].as_str().unwrap(),
            "--permission-mode",
            "default",
        ],
    );
    register(&mut stream);
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440041",
        json!(""),
    ));
    let pre_again = stream.until("control_request");
    assert_eq!(pre_again["request"], pre["request"]);
    assert_eq!(server.requests().len(), 1);
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":pre_again["request_id"],"response":{
            "hookSpecificOutput":{
                "hookEventName":"PreToolUse","permissionDecision":"allow",
                "updatedInput":{"file_path":workspace.path("approved.txt"),"content":"approved"
                }
            }
        }
    }}));
    assert_eq!(stream.until("result")["result"], "Finished after approval");
    assert_eq!(
        std::fs::read_to_string(workspace.path("approved.txt")).unwrap(),
        "approved"
    );
    assert!(!workspace.path("original.txt").exists());
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let messages = requests[1]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(
        messages[1]["content"][0]["input"],
        json!({"path":"original.txt","content":"original"})
    );
    assert_eq!(messages[2]["content"][0]["tool_use_id"], "deferred-write");
    stream.finish();
}
