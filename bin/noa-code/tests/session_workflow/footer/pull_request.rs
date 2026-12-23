use super::support::PR_LOOKUP;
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
use std::collections::VecDeque;

#[test]
fn config_pr_status_footer_controls_lookup_and_saves_to_global_config() {
    let workspace = Workspace::new();
    let command = pr_footer_fixture(&workspace);
    let global = workspace.path("config/.claude.json");
    let trusted = workspace.0.canonicalize().unwrap();
    let initial_global = json!({
        "prStatusFooterEnabled": false,
        "noaCodeFocusView": false,
        "projects": {
            (trusted.to_str().unwrap()): {"hasTrustDialogAccepted": true},
        },
    });
    std::fs::write(&global, initial_global.to_string()).unwrap();
    let settings = workspace.path("config/settings.json");
    let original_settings = json!({
        "disableAgentView": true,
        "prStatusFooterEnabled": true,
        "statusLine": {
            "type": "command",
            "refreshInterval": 1,
            "command": r#"cat > footer-input.json
if test -e observe-stopped && ! grep -q '"pr"' footer-input.json; then
    printf 'FOOTER NO PR\n'
elif test -e footer-ticked; then
    printf 'FOOTER READY\n'
else
    touch footer-ticked
fi"#,
        }
    })
    .to_string();
    std::fs::write(&settings, &original_settings).unwrap();
    let lookup = workspace.path("fixture-lookup");
    let sampled = workspace.path("initial-lookup");
    let stopped = workspace.path("observe-stopped");
    let mut steps = VecDeque::from([
        ("FOOTER READY", "/config prStatusFooterEnabled=true\r"),
        ("Set Show PR status footer to true", ""),
        ("PR #42", "/config prStatusFooterEnabled=false\r"),
        ("Set Show PR status footer to false", ""),
        ("FOOTER NO PR", "/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            steps.pop_front();
            if marker == "FOOTER READY" {
                std::fs::write(&sampled, lookup.exists().to_string()).unwrap();
            }
            if marker == "Set Show PR status footer to false" {
                std::fs::write(&stopped, "").unwrap();
            }
            Some((end, keys.into()))
        },
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert_eq!(
        std::fs::read_to_string(workspace.path("initial-lookup")).unwrap(),
        "false",
        "{screen}"
    );
    assert!(workspace.path("fixture-lookup").is_file(), "{screen}");
    let (_, disabled) = screen
        .split_once("Set Show PR status footer to false")
        .unwrap();
    assert!(!disabled.contains("PR #42"), "{screen}");
    let saved: Value = serde_json::from_slice(&std::fs::read(global).unwrap()).unwrap();
    assert_eq!(saved, initial_global);
    assert_eq!(
        std::fs::read_to_string(settings).unwrap(),
        original_settings
    );
}

#[test]
fn standard_footer_shows_a_linked_pull_request_without_a_status_command() {
    let workspace = Workspace::new();
    let mut command = pr_footer_fixture(&workspace);
    command
        .env("GH_HOST", "unrelated.example.test")
        .env("GH_REPO", "unrelated.example.test/other/app");
    let result = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        &[("PR #42", "/exit\r")],
        true,
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(
        screen.contains("\x1b]8;;https://github.com/team/app/pull/42\x1b\\"),
        "{screen}"
    );
    assert!(screen.contains("Approved"), "{screen}");
}

#[test]
fn pr_url_template_updates_the_footer_and_the_bash_result_link() {
    let workspace = Workspace::new();
    let url = "https://github.com/team/app/pull/56";
    let server = FakeAnthropic::serving(vec![
        tool_batch([("create-review", "bash", json!({"command":"gh pr create"}))]),
        reply("The fixture finished.", "end_turn"),
    ]);
    let mut command = pr_footer_fixture(&workspace);
    command.env("ANTHROPIC_BASE_URL", &server.base);
    let fake = workspace.path("gh");
    let script = PR_LOOKUP.replace(
        "[ \"$2\" = view ]",
        &format!("if [ \"$2\" = create ]; then\n  printf '%s\\n' '{url}'\n  exit 0\nfi\n[ \"$2\" = view ]"),
    );
    noa_code_tools::subprocess::write_started_script(fake, &script).unwrap();
    let settings = json!({
        "prUrlTemplate":"https://review.example.test/{host}/{owner}/{repo}/{number}?source={url}",
        "permissions":{"allow":["Bash(gh pr create)"]},
    });
    let transcript = workspace.path("review.jsonl");
    let result = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &settings.to_string(),
            "--session",
            transcript.to_str().unwrap(),
        ],
        &[
            ("PR #42", "Create the fixture pull request.\r"),
            ("The fixture finished.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    for number in [42, 56] {
        let url = format!("https://github.com/team/app/pull/{number}");
        let destination =
            format!("https://review.example.test/github.com/team/app/{number}?source={url}");
        assert!(
            screen.contains(&format!("\x1b]8;;{destination}\x1b\\")),
            "missing link for PR {number} in {screen}"
        );
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let messages = requests[1]["messages"].to_string();
    assert!(messages.contains(url) && !messages.contains("review.example.test"));
    let saved = std::fs::read_to_string(transcript).unwrap();
    assert!(saved.contains(url) && !saved.contains("review.example.test"));
}

#[test]
fn resumed_transcript_links_saved_bash_results_using_the_current_pr_template() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let transcript = workspace.path("review.jsonl");
    let url = "https://github.com/Team/App/pull/73";
    let destination = "https://reviews.example.test/Team/App/73";
    drop(
        Session::save(
            &transcript,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-5-5".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "Pull request link fixture".into(),
                agent: None,
            },
            &[
                Message {
                    role: Role::User,
                    blocks: vec![Block::Text("Open the review.".into())],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![Block::ToolCall {
                        id: "create".into(),
                        name: "bash".into(),
                        input: json!({"command":"gh pr create"}),
                    }],
                },
                Message {
                    role: Role::User,
                    blocks: vec![Block::ToolResult {
                        call_id: "create".into(),
                        content: format!("exit: 0\n準備完了 {url}"),
                        parts: Vec::new(),
                        is_error: false,
                    }],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![Block::Text("Review #74 is unrelated.".into())],
                },
            ],
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    let original = std::fs::read(&transcript).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CLAUDE_CODE_NO_FLICKER", "0")
        .env("FORCE_HYPERLINK", "1")
        .env("TERM", "xterm");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--resume",
            transcript.to_str().unwrap(),
            "--settings",
            r#"{"disableAgentView":true,"prUrlTemplate":"https://reviews.example.test/{owner}/{repo}/{number}"}"#,
        ],
        &[
            ("Enter send", "\x0f"),
            ("expand tool output", "\x05"),
            ("collapse tool output", "q"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    for visible in ["PR #73", url] {
        assert!(
            screen.contains(&format!(
                "\x1b]8;;{destination}\x1b\\{visible}\x1b]8;;\x1b\\"
            )),
            "{screen}"
        );
    }
    assert!(screen.contains("Review #74 is unrelated."));
    assert!(!screen.contains("https://reviews.example.test/Team/App/74"));
    assert!(std::fs::read(&transcript).unwrap().starts_with(&original));
}

#[test]
fn standard_footer_suggests_installing_gh_for_github() {
    let workspace = Workspace::new();
    let mut command = pr_footer_fixture(&workspace);
    let bin = workspace.path("commands");
    std::fs::create_dir(&bin).unwrap();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|path| path.join("git"))
        .find(|path| path.is_file())
        .unwrap();
    std::os::unix::fs::symlink(git, bin.join("git")).unwrap();
    command.env("PATH", bin);
    let result = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[("install gh for PR status", "/exit\r")],
        true,
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(screen.contains("install gh for PR status"), "{screen}");
}

#[test]
fn standard_footer_suggests_login_and_refreshes_after_authentication() {
    let workspace = Workspace::new();
    let command = pr_footer_fixture(&workspace);
    let fake = workspace.path("gh");
    let script = PR_LOOKUP.replace(
        "[ \"$1\" = pr ]",
        r#"if [ "$1 $2" = 'auth login' ]; then
  touch fixture-authenticated
  exit 0
fi
[ -e fixture-authenticated ] || exit 4
[ "$1" = pr ]"#,
    );
    noa_code_tools::subprocess::write_started_script(fake, &script).unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"disableAgentView":true,"respondToBashCommands":false}"#,
    )
    .unwrap();
    let result = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[
            ("gh auth login for PR status", "!gh auth login\r"),
            ("PR #42", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(screen.contains("gh auth login for PR status"), "{screen}");
    assert!(screen.contains("PR #42"), "{screen}");
}

#[test]
fn standard_footer_suggests_login_when_enterprise_rejects_authentication() {
    let workspace = Workspace::new();
    let mut command = pr_footer_fixture(&workspace);
    workspace.git(&[
        "remote",
        "set-url",
        "origin",
        "git@github.example.test:team/app.git",
    ]);
    command.env("GH_HOST", "github.example.test");
    noa_code_tools::subprocess::write_started_script(
        workspace.path("gh"),
        "printf '%s\\n' 'HTTP 401: Bad credentials (https://github.example.test/api/graphql)' 'Try authenticating with:  gh auth login -h github.example.test' >&2\nexit 1",
    )
    .unwrap();
    let result = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[("gh auth login for PR status", "/exit\r")],
        true,
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(screen.contains("gh auth login for PR status"), "{screen}");
    assert!(!screen.contains("Bad credentials"), "{screen}");
}

#[test]
fn standard_footer_uses_the_saved_login_for_an_unconfigured_github_host() {
    let workspace = Workspace::new();
    let mut command = pr_footer_fixture(&workspace);
    workspace.git(&[
        "remote",
        "set-url",
        "origin",
        "git@github.example.test:team/app.git",
    ]);
    command
        .env("GH_REPO", "github.com/unrelated/other")
        .env("GH_ENTERPRISE_TOKEN", "fixture-environment-only")
        .env("GH_TOKEN", "fixture-public-only");
    noa_code_tools::subprocess::write_started_script(
        workspace.path("gh"),
        r#"set -eu
[ -z "${GH_ENTERPRISE_TOKEN+x}${GITHUB_ENTERPRISE_TOKEN+x}${GH_TOKEN+x}${GITHUB_TOKEN+x}" ]
case "$1 $2" in
  'auth token')
    [ "$*" = 'auth token --hostname github.example.test --no-refresh' ]
    printf 'fixture-saved-login\n'
    ;;
  'pr view')
    [ "$GH_HOST" = github.example.test ]
    [ -z "${GH_REPO+x}" ]
    printf '{"headRefName":"%s","state":"OPEN","url":"https://github.example.test/team/app/pull/42","reviewDecision":"APPROVED"}\n' "$(git symbolic-ref --short HEAD)"
    ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    let result = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[("PR #42", "/exit\r")],
        true,
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(
        screen.contains("\x1b]8;;https://github.example.test/team/app/pull/42\x1b\\"),
        "{screen}"
    );
    assert!(!screen.contains("fixture-saved-login"), "{screen}");
}

#[test]
fn standard_footer_skips_github_lookup_without_a_saved_login_for_an_unconfigured_host() {
    let workspace = Workspace::new();
    let mut command = pr_footer_fixture(&workspace);
    workspace.git(&[
        "remote",
        "set-url",
        "origin",
        "git@github.example.test:team/app.git",
    ]);
    command.env("GH_ENTERPRISE_TOKEN", "fixture-environment-only");
    noa_code_tools::subprocess::write_started_script(
        workspace.path("gh"),
        "if [ \"$1 $2\" = 'auth token' ]; then touch fixture-auth-check; else touch fixture-pr-check; fi\nexit 4",
    )
    .unwrap();
    let fake_glab = workspace.path("glab");
    noa_code_tools::subprocess::write_started_script(&fake_glab, "exit 1").unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        json!({"disableAgentView":true,"statusLine":{
            "type":"command","refreshInterval":1,
            "command":"cat >/dev/null; if test -e fixture-auth-check; then printf 'AUTH CHECK FINISHED\\n'; fi"
        }}).to_string(),
    ).unwrap();
    let result = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[("AUTH CHECK FINISHED", "/exit\r")],
        true,
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(!workspace.path("fixture-pr-check").exists());
    assert!(!screen.contains("for PR status"), "{screen}");
}
