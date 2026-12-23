use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

pub(crate) fn advisor_pairing_error(advisor: &str) -> String {
    let body = json!({
        "type":"error","error":{"type":"invalid_request_error",
        "message":format!("Advisor model '{advisor}' is not supported with executor model 'claude-sonnet-4-6'.")}
    });
    format!(
        "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{body}"
    )
}

pub(crate) fn wait_for_finished_shell(command: impl Fn() -> Command) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = command()
            .args(["agents", "--json", "--all"])
            .output()
            .unwrap();
        let jobs: Value = serde_json::from_slice(&status.stdout).unwrap();
        if jobs[0]["state"] == "done" {
            return jobs[0].clone();
        }
        assert!(Instant::now() < deadline, "{jobs}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub(crate) fn hook_completing_during_edit(workspace: &Workspace) -> String {
    std::fs::write(
        workspace.path("prompt-hook.sh"),
        r#"cat >/dev/null
tries=0
while [ ! -f editor-opened ] && [ "$tries" -lt 150 ]; do
    sleep 0.02
    tries=$((tries + 1))
done
touch hook-finished
printf '%s\n' '{"decision":"block","reason":"The worker completed its hook."}'
"#,
    )
    .unwrap();
    json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"sh ./prompt-hook.sh"
    }]}]}})
    .to_string()
}

pub(crate) fn saved_plan_session(workspace: &Workspace, draft: &str) -> PathBuf {
    use noa_code_agent::MessageLog;
    use noa_code_core::{Block, Message, PlanUpdate, Role, StopReason, ToolOutput};

    let path = workspace.path("planning.jsonl");
    let mut journal = noa_code_agent::Session::create(
        &path,
        noa_code_agent::SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-opus-4-6".into(),
            effort: "low".into(),
            permissions: "plan".into(),
            compaction: false,
            system: "Use the fixture.".into(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    journal
        .append(
            &Message {
                role: Role::User,
                blocks: vec![Block::Text("Draft the parser plan.".into())],
            },
            None,
        )
        .unwrap();
    journal
        .begin_tool_batch(&Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "draft".into(),
                name: "write".into(),
                input: json!({"path":"plans/parser.md","content":draft}),
            }],
        })
        .unwrap();
    journal.dispatch_tools(&[0]).unwrap();
    let output = ToolOutput {
        plan_update: Some(Box::new(PlanUpdate::Draft(draft.into()))),
        ..ToolOutput::ok("Plan written.")
    };
    journal.record_tool_result(0, &output).unwrap();
    journal
        .finish_tool_batch(&Message {
            role: Role::User,
            blocks: vec![output.into_block("draft".into())],
        })
        .unwrap();
    journal
        .append(
            &Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("The draft is ready.".into())],
            },
            Some(&StopReason::EndTurn),
        )
        .unwrap();
    path
}
