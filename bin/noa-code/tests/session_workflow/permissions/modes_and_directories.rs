use crate::support::cli::noa_code;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn headless_permissions_and_plan_use_local_command_notices() {
    for command in [
        "/permissions",
        "/allowed-tools",
        "/plan",
        "/plan make a plan",
        "/auto-mode-setup",
    ] {
        let output = noa_code(None, &["-p", command], "");
        assert!(output.status.success(), "{}", text(&output).1);
        let name = command.split_whitespace().next().unwrap();
        assert_eq!(
            text(&output).0.trim(),
            format!("{name} isn't available in this environment.")
        );
    }
}

#[test]
fn sdk_permission_modes_validate_the_requested_mode_without_a_model() {
    let cases = [
        ("plan", "success", "plan"),
        ("invalid", "error", "invalid_mode"),
        ("bypassPermissions", "error", "mode_unavailable"),
        ("acceptEdits", "success", "acceptEdits"),
    ];
    let input = cases
        .iter()
        .enumerate()
        .map(|(index, (mode, _, _))| {
            format!(
                "{}\n",
                json!({
                    "type":"control_request", "request_id":index.to_string(),
                    "request":{"subtype":"set_permission_mode", "mode":mode},
                })
            )
        })
        .collect::<String>();
    let output = noa_code(
        None,
        &[
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ],
        &input,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let responses: Vec<Value> = text(&output)
        .0
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses.len(), cases.len());
    for (index, ((_, status, expected), message)) in cases.iter().zip(responses).enumerate() {
        let response = &message["response"];
        assert_eq!(response["request_id"], index.to_string());
        assert_eq!(response["subtype"], *status);
        let value = response["response"]["mode"]
            .as_str()
            .or_else(|| response["error_code"].as_str());
        assert_eq!(value, Some(*expected));
    }
}

#[test]
fn print_permission_mode_overrides_the_settings_default() {
    let workspace = Workspace::new();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--settings",
            r#"{"permissions":{"defaultMode":"plan"}}"#,
            "--permission-mode",
            "manual",
            "--output-format",
            "stream-json",
            "--verbose",
            "/context",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (stdout, _) = text(&output);
    let init: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    assert_eq!(init["permissionMode"], "default");
}

#[test]
fn print_add_dir_reports_a_canonical_additional_directory() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("primary")).unwrap();
    std::fs::create_dir(workspace.path("extra")).unwrap();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.path("primary").to_str().unwrap(),
            "--add-dir",
            "../extra",
            "--output-format",
            "stream-json",
            "--verbose",
            "/context",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (stdout, _) = text(&output);
    let init: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    assert_eq!(
        init["additional_directories"],
        json!([workspace.path("extra")])
    );
    assert_eq!(init["cwd"], json!(workspace.path("primary")));
}

#[test]
fn a_reopened_session_does_not_authorize_a_retargeted_directory() {
    let workspace = Workspace::new();
    for name in ["primary", "approved", "other"] {
        std::fs::create_dir(workspace.path(name)).unwrap();
    }
    std::os::unix::fs::symlink(workspace.path("other"), workspace.path("retargeted")).unwrap();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.path("primary").to_str().unwrap(),
            "--approved-directory",
            workspace.path("approved").to_str().unwrap(),
            "--approved-directory",
            workspace.path("retargeted").to_str().unwrap(),
            "--output-format",
            "stream-json",
            "--verbose",
            "/context",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (stdout, stderr) = text(&output);
    let init: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    assert_eq!(
        init["additional_directories"],
        json!([workspace.path("approved")])
    );
    assert!(stderr.contains("approved directory changed"), "{stderr}");
}

#[test]
fn print_add_dir_slash_command_returns_a_local_notice() {
    let workspace = Workspace::new();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--output-format",
            "json",
            "/add-dir ..",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["result"],
        "/add-dir isn't available in this environment."
    );
    assert_eq!(report["num_turns"], 0);
}

#[test]
fn print_cd_returns_a_local_notice_without_a_model() {
    let output = noa_code(None, &["-p", "--output-format", "json", "/cd .."], "");
    assert!(output.status.success(), "{}", text(&output).1);
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["result"], "/cd isn't available in this environment.");
    assert_eq!(reply["num_turns"], 0);
}
