use super::support::pr_footer_fixture;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn standard_footer_keeps_lookup_failures_out_of_the_footer_and_status_line() {
    let workspace = Workspace::new();
    let command = pr_footer_fixture(&workspace);
    noa_code_tools::subprocess::write_started_script(
        workspace.path("gh"),
        "touch fixture-lookup\necho 'fixture lookup failed' >&2\nexit 1",
    )
    .unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        json!({"disableAgentView":true,"statusLine":{
            "type":"command","refreshInterval":1,
            "command":"cat > footer-input.json; if test -e fixture-lookup; then printf 'LOOKUP FINISHED\\n'; fi"
        }}).to_string(),
    ).unwrap();
    let result = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[("LOOKUP FINISHED", "/exit\r")],
        true,
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(!screen.contains("for PR status"), "{screen}");
    assert!(!screen.contains("fixture lookup failed"), "{screen}");
    let input: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("footer-input.json")).unwrap())
            .unwrap();
    assert!(input.get("pr").is_none());
}

#[test]
fn standard_footer_refreshes_after_a_successful_merge_command() {
    let workspace = Workspace::new();
    let mut command = pr_footer_fixture(&workspace);
    command.env("FORCE_HYPERLINK", "0");
    std::fs::write(
        workspace.path("config/settings.json"),
        json!({"disableAgentView":true,"respondToBashCommands":false,"statusLine":{
            "type":"command",
            "command":r#"input=$(cat)
if test -e fixture-merged; then
  case "$input" in
    *'"pr":'*) printf 'WAITING FOR REFRESH\n' ;;
    *) printf 'MERGED REQUEST CLEARED\n' ;;
  esac
fi"#
        }})
        .to_string(),
    )
    .unwrap();
    let result = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        &[
            ("PR #42", "!gh pr merge 42\r"),
            ("MERGED REQUEST CLEARED", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(screen.contains("MERGED REQUEST CLEARED"), "{screen}");
    assert!(!screen.contains("\x1b]8;;https://github.com/team/app/pull/42"));
}

#[test]
fn standard_footer_disables_lookup_for_any_nonempty_nonessential_flag() {
    let workspace = Workspace::new();
    let mut command = pr_footer_fixture(&workspace);
    command.env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "0");
    std::fs::write(
        workspace.path("config/settings.json"),
        json!({"disableAgentView":true,"statusLine":{
            "type":"command","refreshInterval":1,
            "command":"cat > footer-input.json; if test -e footer-ticked; then printf 'FOOTER REFRESHED\n'; else touch footer-ticked; fi"
        }}).to_string(),
    ).unwrap();
    let result = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        &[("FOOTER REFRESHED", "/exit\r")],
        true,
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(!workspace.path("fixture-lookup").exists());
    let input: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("footer-input.json")).unwrap())
            .unwrap();
    assert!(input.get("pr").is_none());
}

#[test]
fn configured_status_line_updates_the_pull_request_after_the_branch_changes() {
    let workspace = Workspace::new();
    workspace.init_git();
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.test",
        "commit",
        "--allow-empty",
        "-m",
        "Start fixture",
    ]);
    workspace.git(&["switch", "-c", "feature"]);
    workspace.git(&["remote", "add", "origin", "git@github.com:team/app.git"]);
    let commands = workspace.path("commands");
    std::fs::create_dir(&commands).unwrap();
    let fake = commands.join("gh");
    noa_code_tools::subprocess::write_started_script(&fake, r#"set -eu
[ "$1" = pr ] && [ "$2" = view ] && [ "$3" = --json ]
branch=$(git symbolic-ref --short HEAD)
case "$branch" in
  feature) printf '%s\n' '{"headRefName":"feature","state":"OPEN","url":"https://github.com/team/app/pull/42","reviewDecision":"APPROVED"}' ;;
  merged) printf '%s\n' '{"headRefName":"merged","state":"MERGED","url":"https://github.com/team/app/pull/45","reviewDecision":"APPROVED"}' ;;
esac
"#).unwrap();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"disableAgentView":true,"statusLine":{
            "type":"command",
            "command":r#"input=$(cat)
case "$input" in
  *'"pr":{'*'"number":42'*'"review_state":"approved"'*) printf 'APPROVED PR VISIBLE\n' ;;
  *'"pr":'*) printf 'WRONG PR VISIBLE\n' ;;
  *) printf 'NO OPEN REQUEST\n' ;;
esac"#
        }})
        .to_string(),
    )
    .unwrap();
    let path = std::env::join_paths(
        std::iter::once(commands).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("PATH", path)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm");
    let mut switched = false;
    let result = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        true,
        move |screen| {
            if !switched {
                let end = terminal_prompt(screen, "APPROVED PR VISIBLE")?;
                workspace.git(&["switch", "-c", "merged"]);
                switched = true;
                Some((end, String::new()))
            } else {
                terminal_prompt(screen, "NO OPEN REQUEST").map(|end| (end, "/exit\r".into()))
            }
        },
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(screen.contains("APPROVED PR VISIBLE"), "{screen}");
    assert!(screen.contains("NO OPEN REQUEST"), "{screen}");
    assert!(!screen.contains("WRONG PR VISIBLE"), "{screen}");
}

#[test]
fn footer_links_match_turn_output_alongside_status_line_and_reset_on_clear() {
    let workspace = Workspace::new();
    let state = Workspace::new();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::write(workspace.path("fixture.txt"), "Tool result ITEM-24\n").unwrap();
    std::fs::write(
        state.path("settings.json"),
        json!({
            "statusLine":{"type":"command","command":"printf 'Fixture status\\n'"},
            "footerLinksRegexes":[{
                "type":"regex","pattern":"ITEM-(?<id>[0-9]+)",
                "url":"https://tracker.example.invalid/tickets/{id}","label":"Ticket {id}"
            }]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        r#"{"footerLinksRegexes":[{"type":"regex","pattern":"ITEM-(?<id>[0-9]+)","url":"https://project.example.invalid/{id}"}]}"#,
    ).unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("read-1", "read", json!({"path":"fixture.txt"}))]),
        reply("First answer ITEM-56.", "end_turn"),
        reply("New answer ITEM-78.", "end_turn"),
    ]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("NOA_TEST_TERMINAL_COLUMNS", "100")
        .env("FORCE_HYPERLINK", "1")
        .env("CLAUDE_CODE_NO_FLICKER", "0")
        .env("TERM", "xterm");
    let link = |id: &str| format!("\x1b]8;;https://tracker.example.invalid/tickets/{id}\x1b\\");
    let (tool_link, first_link, second_link) = (link("24"), link("56"), link("78"));
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--model",
            "claude-sonnet-5-5",
            "--trust-project-instructions",
            "--settings",
            r#"{"disableAgentView":true}"#,
        ],
        &[
            ("Fixture status", ""),
            ("Enter send", "Read the fixture for ITEM-99.\r"),
            (&tool_link, ""),
            (&first_link, ""),
            ("Enter send", "/clear\r"),
            ("Started a new conversation.", ""),
            ("Enter send", "Check the new fixture.\r"),
            (&second_link, ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let (first, second) = screen.split_once("Started a new conversation.").unwrap();
    assert!(first.contains("Fixture status"), "{screen}");
    assert!(
        first.contains(&tool_link) && first.contains(&first_link),
        "{screen}"
    );
    assert!(second.contains(&second_link), "{screen}");
    assert!(
        !second.contains(&tool_link) && !second.contains(&first_link),
        "{screen}"
    );
    assert!(!screen.contains(&link("99")), "{screen}");
    assert!(
        !screen.contains("https://project.example.invalid/"),
        "{screen}"
    );
    assert_eq!(server.requests().len(), 3);
}
