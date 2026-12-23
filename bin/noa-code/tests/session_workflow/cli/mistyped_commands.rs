use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;

#[test]
fn mistyped_top_level_commands_suggest_a_command_before_starting_a_session() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["a model reply would be a regression"]);
    for (args, command) in [
        (&["plguin"][..], "plugin"),
        (&["pluginn", "eval"][..], "plugin"),
        (&["--verbose", "MCP"][..], "mcp"),
        (&["pluginsx"][..], "plugins"),
        (&["agants"][..], "agents"),
        (&["auto-mdoe"][..], "auto-mode"),
        (&["--", "pugin"][..], "plugin"),
        (&["--init-only", "plguin"][..], "plugin"),
        (&["--init", "plguin"][..], "plugin"),
    ] {
        let output = noa_code_command(Some(&server), None)
            .current_dir(&workspace.0)
            .args(args)
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert_eq!(output.status.code(), Some(1), "{args:?} {stdout} {stderr}");
        assert!(stdout.is_empty(), "{stdout}");
        assert!(
            stderr.contains(&format!("Did you mean noa-code {command}?")),
            "{args:?} {stderr}"
        );
    }
    assert!(server.requests().is_empty());
}

#[test]
fn mistyped_command_name_in_resume_uses_normal_session_resolution() {
    let workspace = Workspace::new();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args(["--resume", "missing-test-session", "plguin"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let stderr = text(&output).1;
    assert!(
        stderr.contains("no matching session") || stderr.contains("Cannot resume"),
        "{stderr}"
    );
    assert!(!stderr.contains("Did you mean"), "{stderr}");
}

#[test]
fn explicit_print_and_ordinary_prompts_still_reach_the_model() {
    let workspace = Workspace::new();
    let server =
        FakeAnthropic::answering(&["prompt received", "prompt received", "prompt received"]);
    let cases = [
        (&["-p", "plguin"][..], "plguin"),
        (&["plg"][..], "plg"),
        (
            &["plguin is a spelling exercise"][..],
            "plguin is a spelling exercise",
        ),
    ];
    for (args, _) in cases {
        let output = noa_code_command(Some(&server), None)
            .current_dir(&workspace.0)
            .args(args)
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{args:?} {stderr}");
        assert_eq!(stdout.trim(), "prompt received");
        assert!(!stderr.contains("Did you mean"), "{stderr}");
    }
    let requests = server.requests();
    assert_eq!(requests.len(), cases.len());
    for (request, (_, task)) in requests.iter().zip(cases) {
        assert!(request["messages"].to_string().contains(task));
    }
}
