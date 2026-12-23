use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::process::Stdio;

#[test]
fn print_reload_skills_reports_the_catalog_without_opening_a_model() {
    let workspace = Workspace::new();
    let skill = workspace.path(".claude/skills/check");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "Check the project.").unwrap();
    let output = noa_code(
        None,
        &[
            "-p",
            "--output-format",
            "json",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "/reload-skills",
        ],
        "",
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        result["result"],
        "Reloaded skills: 1 available · 0 added · 0 removed."
    );
    assert_eq!(result["num_turns"], 0);
}

#[test]
fn repl_reload_skills_dispatches_before_automatic_model_routing() {
    let workspace = Workspace::new();
    let output = noa_code(
        None,
        &[
            "repl",
            "--plain",
            "--auto-route",
            "--cwd",
            workspace.0.to_str().unwrap(),
        ],
        "/reload-skills\n/reload-skills extra\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stdout.contains("Reloaded skills: 0 available · 0 added · 0 removed."),
        "{stdout}"
    );
    assert!(stdout.contains("Usage: /reload-skills"), "{stdout}");
}

#[test]
fn sdk_reload_skills_picks_up_commands_added_and_removed_after_startup() {
    let workspace = Workspace::new();
    let claude = workspace.path("config");
    let commands = workspace.path(".claude/commands");
    let old = commands.join("old.md");
    std::fs::create_dir_all(&claude).unwrap();
    std::fs::create_dir_all(&commands).unwrap();
    std::fs::write(&old, "Old instructions.").unwrap();
    let settings = json!({"hooks":{"UserPromptExpansion":[{"matcher":"^fresh$","hooks":[{
        "type":"command","command":"cat > expansion.json; printf 'fixture stopped' >&2; exit 2"
    }]}]}})
    .to_string();
    let mut child = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &claude)
        .env("XDG_STATE_HOME", &workspace.0)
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
            "--settings",
            &settings,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, events) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if send
                .send(serde_json::from_str::<Value>(&line.unwrap()).unwrap())
                .is_err()
            {
                break;
            }
        }
    });
    let mut stream = PrintStream {
        child,
        events,
        reader,
    };
    stream.send(json!({"type":"user","message":{"role":"user","content":"/context all"}}));
    let initial = stream.until("result");
    let session = initial["session_id"].clone();
    assert!(session.is_string());

    std::fs::remove_file(old).unwrap();
    std::fs::write(commands.join("fresh.md"), "Inspect $ARGUMENTS.").unwrap();
    stream.send(json!({"type":"user","message":{"role":"user","content":"/reload-skills"}}));
    let reloaded = stream.until("result");
    assert_eq!(
        reloaded["result"], "Reloaded skills: 1 available · 1 added · 1 removed.",
        "{reloaded}"
    );
    assert_eq!(reloaded["session_id"], session);
    assert_eq!(reloaded["num_turns"], 0);

    stream.send(json!({"type":"user","message":{"role":"user","content":"/fresh fixture"}}));
    let result = stream.until("result");
    assert_eq!(result["session_id"], session);
    assert_eq!(result["num_turns"], 0);
    let hook: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("expansion.json")).unwrap()).unwrap();
    assert_eq!(hook["command_name"], "fresh");
    assert_eq!(hook["command_args"], "fixture");
    stream.finish();
}
