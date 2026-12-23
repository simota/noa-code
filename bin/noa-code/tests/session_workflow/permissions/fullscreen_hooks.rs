use super::support::fullscreen_permission;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::permission_fixtures::hook_permission_terminal;
use crate::support::permission_fixtures::pre_tool_use_ask_hook;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::process::Output;

#[test]
fn fullscreen_permission_click_allows_the_requested_write() {
    fullscreen_permission_mouse("\x1b[<0;3;23M\x1b[<0;3;23m", true);
}

#[test]
fn fullscreen_permission_drag_does_not_allow_and_click_can_deny() {
    fullscreen_permission_mouse(
        concat!(
            "\x1b[<0;3;23M\x1b[<32;11;23M\x1b[<32;3;23M\x1b[<0;3;23m",
            "\x1b[<0;11;23M\x1b[<0;11;23m"
        ),
        false,
    );
}

#[test]
fn fullscreen_pre_tool_use_approval_comments_accompany_the_tool_results() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "hook-allow",
            "write",
            json!({"path":"allowed.txt","content":"Allowed"}),
        )]),
        tool_batch([(
            "hook-deny",
            "write",
            json!({"path":"denied.txt","content":"Denied"}),
        )]),
        reply("Hook decisions received.", "end_turn"),
    ]);
    let output = fullscreen_hook_permission(
        &workspace,
        &config,
        &server,
        &[
            ("Enter send", "Write the two files.\r"),
            ("[settings] Hook required confirmation.", ""),
            ("nothing chosen", "\t"),
            ("── Allow comment", "Keep it in this directory.\r"),
            ("nothing chosen", "\x1b[C\t"),
            ("── Deny comment", "Summarize the second change instead.\r"),
            ("Hook decisions received.", ""),
            ("Enter send", "/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(
        std::fs::read_to_string(workspace.path("allowed.txt")).unwrap(),
        "Allowed"
    );
    assert!(!workspace.path("denied.txt").exists());
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let result = |index: usize, id: &str| {
        requests[index]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .find(|block| block["tool_use_id"] == id)
            .unwrap()
    };
    let approved = result(1, "hook-allow");
    assert_eq!(approved["is_error"], false);
    let [tool_result, comment] = approved["content"].as_array().unwrap().as_slice() else {
        panic!("expected the tool output followed by the user's comment: {approved}");
    };
    assert!(
        tool_result["text"]
            .as_str()
            .unwrap()
            .contains("allowed.txt")
    );
    assert_eq!(
        comment["text"],
        "User comment on approval: Keep it in this directory."
    );
    let rejected = result(2, "hook-deny");
    assert_eq!(rejected["is_error"], true);
    assert_eq!(
        rejected["content"],
        "Hook required confirmation.\n\nUser denied this action: Summarize the second change instead."
    );
}

#[test]
fn fullscreen_pre_tool_use_empty_denial_stops_the_remaining_approvals_and_tools() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            (
                "hook-first",
                "write",
                json!({"path":"first.txt","content":"First"}),
            ),
            (
                "hook-second",
                "write",
                json!({"path":"second.txt","content":"Second"}),
            ),
        ]),
        reply("New turn answered.", "end_turn"),
    ]);
    let output = fullscreen_hook_permission(
        &workspace,
        &config,
        &server,
        &[
            ("Enter send", "Write both files.\r"),
            ("nothing chosen", "\x1b[C\t"),
            ("── Deny comment", "\r"),
            ("Turn interrupted. Submit a new prompt to continue.", ""),
            ("Enter send", "Start an independent turn.\r"),
            ("New turn answered.", ""),
            ("Enter send", "/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(!workspace.path("first.txt").exists());
    assert!(!workspace.path("second.txt").exists());
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let followup = format!(
        "{}\n\nStart an independent turn.",
        noa_code_agent::INTERRUPTED_TURN_CONTEXT
    );
    assert_eq!(
        user_texts(&requests[1]).last().map(String::as_str),
        Some(followup.as_str())
    );
    let results = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().unwrap())
        .filter(|block| block["type"] == "tool_result")
        .collect::<Vec<_>>();
    let [first, second] = results.as_slice() else {
        panic!("expected a denial and a skipped call: {results:?}");
    };
    assert_eq!(first["tool_use_id"], "hook-first");
    assert_eq!(second["tool_use_id"], "hook-second");
    assert_eq!(first["is_error"], true);
    assert_eq!(second["is_error"], true);
    let mut reasons = results
        .iter()
        .map(|result| result["content"].as_str().unwrap())
        .collect::<Vec<_>>();
    reasons.sort_unstable();
    assert_eq!(
        reasons,
        [
            "Hook required confirmation.\nThe user denied permission.",
            "Tool call skipped because the user interrupted the turn.",
        ]
    );
}

#[test]
fn fullscreen_pre_tool_use_displays_the_plugin_and_skill_approval_sources() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let plugin = workspace.path("fixture-plugin");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        json!({"name":"review-fixture","hooks":{"PreToolUse":[{
            "matcher":"Write","hooks":[pre_tool_use_ask_hook(None)]
        }]}})
        .to_string(),
    )
    .unwrap();
    let skill = workspace.path(".claude/skills/review-question");
    std::fs::create_dir_all(&skill).unwrap();
    let skill_hook = pre_tool_use_ask_hook(Some("Review the fixture question."));
    std::fs::write(
        skill.join("SKILL.md"),
        format!(
            "---\ndescription: Request a fixture choice\nhooks: {{PreToolUse: [{{matcher: AskUserQuestion, hooks: [{skill_hook}]}}]}}\n---\nAsk a fixture question.\n"
        ),
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "plugin-write",
            "write",
            json!({"path":"approved.txt","content":"Fixture"}),
        )]),
        reply("Plugin fixture written.", "end_turn"),
        tool_batch([(
            "skill-question",
            "AskUserQuestion",
            json!({"questions":[{
                "question":"Which shape do you prefer?",
                "header":"Shape",
                "multiSelect":false,
                "options":[
                    {"label":"Circle","description":"A circle"},
                    {"label":"Square","description":"A square"}
                ]
            }]}),
        )]),
        reply("Fixture answer received.", "end_turn"),
    ]);
    let output = terminal_sequence_with_stdout(
        hook_permission_terminal(&workspace, &config, &server),
        &[
            "--trust-project-instructions",
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "--permission-mode",
            "acceptEdits",
        ],
        &[
            ("Enter send", "Write the fixture.\r"),
            ("[plugin:review-fixture]", ""),
            ("nothing chosen", "\t"),
            ("── Allow comment", "\r"),
            ("Plugin fixture written.", ""),
            ("Enter send", "/review-question\r"),
            ("[skill] Review the fixture question.", ""),
            ("Which shape do you prefer?", "2"),
            ("Fixture answer received.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(
        std::fs::read_to_string(workspace.path("approved.txt")).unwrap(),
        "Fixture"
    );
    let requests = server.requests();
    let answer = requests[3]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().unwrap())
        .find(|part| part["tool_use_id"] == "skill-question")
        .unwrap();
    assert_eq!(
        answer["content"],
        "User answers\n- Which shape do you prefer? Square"
    );
}

fn fullscreen_hook_permission(
    workspace: &Workspace,
    config: &Workspace,
    server: &FakeAnthropic,
    steps: &[(&str, &str)],
) -> Output {
    let settings = json!({
        "hooks":{"PreToolUse":[{"matcher":"Write","hooks":[
            pre_tool_use_ask_hook(Some("Hook required confirmation."))
        ]}]}
    })
    .to_string();
    terminal_sequence_with_stdout(
        hook_permission_terminal(workspace, config, server),
        &["--trust-project-instructions", "--settings", &settings],
        steps,
        true,
    )
}

fn fullscreen_permission_mouse(keys: &str, allowed: bool) {
    let mut steps = vec![("[Allow] [Deny]", keys)];
    if !allowed {
        steps.extend([
            ("Turn interrupted. Submit a new prompt to continue.", ""),
            ("Enter send", "Start a new turn after the rejection.\r"),
        ]);
    }
    let (workspace, result) = fullscreen_permission(true, &steps);
    assert_eq!(result["is_error"], !allowed);
    assert_eq!(workspace.path("note.txt").is_file(), allowed);
    if allowed {
        assert_eq!(
            std::fs::read_to_string(workspace.path("note.txt")).unwrap(),
            "Approved fixture"
        );
    }
}
