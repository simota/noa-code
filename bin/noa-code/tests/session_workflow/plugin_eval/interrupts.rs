use super::support::eval_context_workspace;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::sse_reply;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[test]
fn plugin_eval_timeout_shuts_down_real_stdio_servers() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\ntimeout_seconds: 2\n---\nSay done.",
        ),
        (
            "evals/check/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            "evals/check/graders/file.md",
            "---\ntype: file_exists\npath: 'progress.txt'\n---\n",
        ),
        (
            "server.py",
            r#"
from pathlib import Path
import os
import signal
import sys

root = Path(os.environ["CLAUDE_PLUGIN_ROOT"])
def stop(*_):
    (root / "stopped").touch()
    sys.exit(0)
signal.signal(signal.SIGINT, stop)
signal.alarm(8)
Path("progress.txt").write_text("Work was retained before shutdown.")
(root / "started").touch()
signal.pause()
"#,
        ),
    ]);
    std::fs::write(
        workspace.path(".mcp.json"),
        json!({"mcpServers":{"slow":{"command":"python3","args":["${CLAUDE_PLUGIN_ROOT}/server.py"]}}}).to_string(),
    )
    .unwrap();
    let server = FakeAnthropic::answering(&[]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--mocks",
            "off",
            "--ablation",
            "none",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let run = &report["cases"][0]["arms"]["with"][0];
    assert_eq!(run["error"], "Timed out after 2s");
    assert_eq!(run["score"], 0.5);
    assert_eq!(run["graders"][1]["passed"], true);
    assert_eq!(
        run["graders"][1]["evidence"]["paths"],
        json!(["progress.txt"])
    );
    assert!(workspace.path("started").is_file());
    assert!(workspace.path("stopped").is_file());
    assert!(server.requests().is_empty());
}

#[test]
fn plugin_eval_grades_retained_output_at_the_turn_cap() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\nmax_turns: 1\n---\nWrite result.txt.",
        ),
        (
            "evals/check/graders/file.md",
            "---\ntype: regex\ntarget: {source: file, path: result.txt}\npattern: '^retained$'\n---\n",
        ),
        (
            "evals/check/graders/output.md",
            "---\ntype: regex\npattern: '^Preparing the result[.]$'\n---\n",
        ),
        (
            "evals/check/graders/tool.md",
            "---\ntype: tool_used\ntool: Write\n---\n",
        ),
    ]);
    let server = FakeAnthropic::serving(vec![sse_reply(&[
        json!({"type":"message_start","message":{"usage":{}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Preparing the result."}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"write","name":"write","input":{}}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":r#"{"path":"result.txt","content":"retained"}"#}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
        json!({"type":"message_stop"}),
    ])]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--allow-tools",
            "Write",
            "--json",
        ])
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let run = &report["cases"][0]["arms"]["with"][0];
    assert_eq!(run["error"], "Eval model ended with error_max_turns");
    assert_eq!(run["score"], 1.0);
    assert_eq!(run["passed"], true);
    assert_eq!(run["turns"], 1);
    assert_eq!(run["graders"].as_array().unwrap().len(), 3);
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn plugin_eval_interrupt_saves_completed_runs_and_stops_active_servers() {
    let (workspace, output) = signal_plugin_eval("-INT", "results.json");
    assert_eq!(output.status.code(), Some(130), "{:?}", text(&output));
    assert_eq!(text(&output).0.trim(), "Wrote results.json");
    assert!(workspace.path("active-stopped").is_file());
    assert!(!workspace.path("pending-started").exists());
    let json = std::fs::read(workspace.path("results.json")).unwrap();
    assert_eq!(
        json,
        std::fs::read(workspace.path("report/aggregate-result.json")).unwrap()
    );
    let report: Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(report["partial"], true);
    assert_eq!(report["partialReason"], "interrupted");
    assert_eq!(report["cases"][0]["arms"]["with"][0]["score"], 1.0);
    let interrupted = &report["cases"][1]["arms"]["with"][0];
    assert_eq!(interrupted["error"], "Eval interrupted");
    assert_eq!(interrupted["score"], 0.0);
    assert_eq!(report["cases"][2]["arms"]["with"], json!([]));
}

#[test]
fn plugin_eval_termination_saves_partial_results_and_stops_active_servers() {
    let (workspace, output) = signal_plugin_eval("-TERM", "results.json");
    assert_eq!(output.status.code(), Some(143), "{:?}", text(&output));
    assert!(workspace.path("active-stopped").is_file());
    assert!(!workspace.path("pending-started").exists());
    let report: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("results.json")).unwrap()).unwrap();
    assert_eq!(report["partial"], true);
    assert_eq!(report["partialReason"], "interrupted");
    assert_eq!(report["cases"][0]["arms"]["with"][0]["score"], 1.0);
}

#[test]
fn plugin_eval_keeps_the_interrupt_status_when_required_json_cannot_be_written() {
    let (workspace, output) = signal_plugin_eval("-INT", "server.py/results.json");
    assert_eq!(output.status.code(), Some(130), "{:?}", text(&output));
    assert!(output.stdout.is_empty());
    assert!(text(&output).1.contains("could not write --json result"));
    let report: Value = serde_json::from_slice(
        &std::fs::read(workspace.path("report/aggregate-result.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["partial"], true);
    assert_eq!(report["partialReason"], "interrupted");
    assert_eq!(report["cases"][0]["arms"]["with"][0]["score"], 1.0);
    assert!(workspace.path("report/report.html").is_file());
}

fn signal_plugin_eval(signal: &str, json_path: &str) -> (Workspace, Output) {
    let workspace = eval_context_workspace(&[
        (
            "evals/01-done/prompt.md",
            "---\nruns: 1\n---\nFinish this case.",
        ),
        (
            "evals/02-active/prompt.md",
            "---\nruns: 1\ntimeout_seconds: 15\nenv: {EVAL_PHASE: active}\n---\nThis case is interrupted.",
        ),
        (
            "evals/03-pending/prompt.md",
            "---\nruns: 1\nenv: {EVAL_PHASE: pending}\n---\nThis case must stay queued.",
        ),
        (
            "server.py",
            r#"
import json
import os
from pathlib import Path
import signal
import sys

root = Path(os.environ["CLAUDE_PLUGIN_ROOT"])
phase = os.environ.get("EVAL_PHASE", "done")
if phase != "done":
    def stop(*_):
        (root / (phase + "-stopped")).touch()
        sys.exit(0)
    signal.signal(signal.SIGINT, stop)
    signal.alarm(12)
    (root / (phase + "-started")).touch()
    signal.pause()
for line in sys.stdin:
    frame = json.loads(line)
    if "id" not in frame:
        continue
    if frame["method"] == "initialize":
        result = {"protocolVersion":"2024-11-05","capabilities":{"tools":{}},
                  "serverInfo":{"name":"fixture","version":"1"}}
    else:
        result = {"tools":[]}
    print(json.dumps({"jsonrpc":"2.0","id":frame["id"],"result":result}), flush=True)
"#,
        ),
    ]);
    for name in ["01-done", "02-active", "03-pending"] {
        let path = workspace.path(&format!("evals/{name}/graders"));
        std::fs::create_dir(&path).unwrap();
        std::fs::write(
            path.join("answer.md"),
            "---\ntype: regex\npattern: '^done$'\n---\n",
        )
        .unwrap();
    }
    std::fs::write(
        workspace.path(".mcp.json"),
        json!({"mcpServers":{"fixture":{"command":"python3","args":["${CLAUDE_PLUGIN_ROOT}/server.py"]}}}).to_string(),
    ).unwrap();
    let server = FakeAnthropic::answering(&["done"]);
    let child = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--mocks",
            "off",
            "--output-dir",
            "report",
            "--json",
            json_path,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !workspace.path("active-started").is_file() {
        assert!(Instant::now() < deadline, "second run never started");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        Command::new("kill")
            .args([signal, &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let output = child.wait_with_output().unwrap();
    assert_eq!(server.requests().len(), 1);
    (workspace, output)
}
