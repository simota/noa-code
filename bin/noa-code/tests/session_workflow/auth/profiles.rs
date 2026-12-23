use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn federation_cli_reports_configuration_and_protects_identity_tokens_from_gateways() {
    let workspace = Workspace::new();
    let profile = workspace.path("profile");
    let missing = workspace.path("private-oidc-fixture");
    std::fs::create_dir(&profile).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &profile)
            .env("CLAUDE_CONFIG_DIR", &profile)
            .env("ANTHROPIC_CONFIG_DIR", &profile)
            .env("XDG_STATE_HOME", &profile)
            .env(
                "ANTHROPIC_ORGANIZATION_ID",
                "00000000-0000-0000-0000-000000000000",
            )
            .env("ANTHROPIC_FEDERATION_RULE_ID", "fdrl_fixture")
            .env("ANTHROPIC_IDENTITY_TOKEN_FILE", &missing)
            .env("ANTHROPIC_IDENTITY_TOKEN", "literal.identity.fixture")
            .current_dir(&workspace.0);
        command
    };
    let status = command()
        .args(["auth", "status", "--json"])
        .output()
        .unwrap();
    assert!(status.status.success(), "{}", text(&status).1);
    let report: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(report["loggedIn"], true);
    assert_eq!(report["authMethod"], "oauth_token");
    assert!(report.get("apiKeySource").is_none());
    assert!(!text(&status).0.contains("literal.identity.fixture"));
    assert!(!text(&status).0.contains("private-oidc-fixture"));
    let status = command()
        .args(["auth", "status", "--text"])
        .output()
        .unwrap();
    assert!(text(&status).0.contains("Profile: env-quad"));
    let overridden = command()
        .env("ANTHROPIC_API_KEY", "fixture-api-key")
        .env("ANTHROPIC_PROFILE", "unavailable-profile")
        .args(["auth", "status"])
        .output()
        .unwrap();
    assert!(overridden.status.success(), "{}", text(&overridden).1);
    let report: Value = serde_json::from_slice(&overridden.stdout).unwrap();
    assert_eq!(report["authMethod"], "api_key");
    let bare = command()
        .args(["--bare", "auth", "status"])
        .output()
        .unwrap();
    assert_eq!(bare.status.code(), Some(1));

    let launch = ["-p", "--model", "sonnet", "Federation fixture"];
    let direct = command().args(launch).output().unwrap();
    let (stdout, stderr) = text(&direct);
    let diagnostic = format!("{stdout}\n{stderr}");
    assert!(
        diagnostic.contains("Workload Identity Federation: cannot open the identity token file"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("private-oidc-fixture"));
    assert!(!diagnostic.contains("literal.identity.fixture"));
    let proxy = command()
        .env("ANTHROPIC_BASE_URL", "https://proxy.invalid/")
        .args(launch)
        .output()
        .unwrap();
    assert!(!proxy.status.success());
    let (stdout, stderr) = text(&proxy);
    assert!(
        format!("{stdout}\n{stderr}")
            .contains("Workload Identity Federation requires the direct Claude API endpoint")
    );
}

#[test]
fn named_console_profile_controls_authentication_and_background_status() {
    let workspace = Workspace::new();
    let bin = workspace.path("bin");
    let config = workspace.path("ant-profile");
    let personal = workspace.path("personal");
    let calls = workspace.path("ant-calls");
    std::fs::create_dir(&bin).unwrap();
    std::fs::create_dir(&personal).unwrap();
    std::fs::create_dir_all(config.join("configs")).unwrap();
    for name in ["default", "active-profile", "work-profile"] {
        std::fs::write(
            config.join("configs").join(format!("{name}.json")),
            r#"{"version":"1.0","authentication":{"type":"user_oauth"},"base_url":"https://api.anthropic.com"}"#,
        )
        .unwrap();
    }
    let ant = bin.join("ant");
    noa_code_tools::subprocess::write_executable(
        &ant,
        r#"#!/bin/sh
test "$ANTHROPIC_BASE_URL" = https://api.anthropic.com || exit 18
test -z "${ANTHROPIC_PROFILE-}${ANTHROPIC_API_KEY-}${ANTHROPIC_IDENTITY_TOKEN-}" || exit 19
printf '%s|%s\n' "$*" "$ANTHROPIC_CONFIG_DIR" >> "$NOA_ANT_FIXTURE_CALLS"
printf '%s\n' 'private-token-fixture'
printf '%s\n' 'private-diagnostic-fixture' >&2
exit 17
"#,
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("TERM", "xterm")
            .env("HOME", &personal)
            .env("CLAUDE_CONFIG_DIR", &personal)
            .env("XDG_STATE_HOME", &personal)
            .env("ANTHROPIC_CONFIG_DIR", &config)
            .env("NOA_ANT_FIXTURE_CALLS", &calls)
            .current_dir(&workspace.0);
        command
    };
    let status = |mut command: Command| {
        let result = command.args(["auth", "status", "--text"]).output().unwrap();
        assert!(result.status.success(), "{}", text(&result).1);
        text(&result).0
    };
    assert!(status(command()).contains("Profile: default · Claude Console"));
    std::fs::write(config.join("active_config"), "active-profile\n").unwrap();
    assert!(status(command()).contains("Profile: active-profile · Claude Console"));
    let federation = || {
        let mut command = command();
        command
            .env("ANTHROPIC_ORGANIZATION_ID", "organization-fixture")
            .env("ANTHROPIC_FEDERATION_RULE_ID", "fdrl_fixture")
            .env("ANTHROPIC_IDENTITY_TOKEN", "private.oidc.fixture");
        command
    };
    assert!(status(federation()).contains("Profile: env-quad"));
    let named = || {
        let mut command = federation();
        command.env("ANTHROPIC_PROFILE", "work-profile");
        command
    };
    assert!(status(named()).contains("Profile: work-profile · Claude Console"));
    let mut explicit_key = named();
    explicit_key.env("ANTHROPIC_API_KEY", "fixture-key");
    assert!(status(explicit_key).contains("API key: ANTHROPIC_API_KEY"));
    assert!(!calls.exists());

    let prompt = ["-p", "--model", "sonnet", "Console profile fixture"];
    let proxy = named()
        .env("ANTHROPIC_BASE_URL", "https://proxy.invalid/")
        .args(prompt)
        .output()
        .unwrap();
    assert!(!proxy.status.success());
    let (stdout, stderr) = text(&proxy);
    assert!(
        format!("{stdout}\n{stderr}")
            .contains("Claude Console profiles require the direct Claude API endpoint")
    );
    assert!(!calls.exists());
    let printed = named().args(prompt).output().unwrap();
    let (stdout, stderr) = text(&printed);
    let diagnostic = format!("{stdout}\n{stderr}");
    assert!(
        diagnostic.contains("ant auth login --profile work-profile"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("private-token-fixture"));
    assert!(!diagnostic.contains("private-diagnostic-fixture"));
    assert!(!diagnostic.contains("private.oidc.fixture"));
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap().trim(),
        format!(
            "auth print-credentials --profile work-profile --access-token|{}",
            config.display()
        )
    );

    let id = "7044dcfa-7440-49ad-9af0-69bd637f633c";
    let started = named()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--model",
            "sonnet",
            "/color blue",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let mut attach = command();
    attach.env("ANTHROPIC_PROFILE", "active-profile");
    let output = terminal_sequence(
        attach,
        &["attach", id],
        &[("noa-code> ", "/status\r"), ("work-profile", "/detach\r")],
    );
    let stopped = command()
        .args(["daemon", "stop", "--any"])
        .output()
        .unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let (stdout, stderr) = text(&output);
    let screen = format!("{stdout}\n{stderr}");
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("work-profile · Claude Console"), "{screen}");
    assert!(!screen.contains("active-profile · Claude Console"));
    assert!(!config.join("operation.lock").exists());
}

#[test]
fn console_auth_login_uses_an_isolated_profile_and_logout_clears_it() {
    let workspace = Workspace::new();
    let bin = workspace.path("bin");
    let profile = workspace.path("profile");
    let state = workspace.path("state");
    let calls = workspace.path("ant-calls");
    std::fs::create_dir(&bin).unwrap();
    std::fs::create_dir(&profile).unwrap();
    let ant = bin.join("ant");
    noa_code_tools::subprocess::write_executable(
        &ant,
        r#"#!/bin/sh
test -z "${ANTHROPIC_API_KEY-}${ANTHROPIC_AUTH_TOKEN-}${ANTHROPIC_PROFILE-}${ANTHROPIC_BASE_URL-}${ANTHROPIC_IDENTITY_TOKEN-}" || exit 19
printf '%s|%s\n' "$*" "$ANTHROPIC_CONFIG_DIR" >> "$NOA_ANT_FIXTURE_CALLS"
case "$2" in
    login) exit 0 ;;
    print-credentials)
        printf '%s\n' 'private-token-fixture'
        printf '%s\n' 'private-diagnostic-fixture' >&2
        exit 17 ;;
    logout) test "${NOA_FAIL_LOGOUT-}" != 1 ;;
    *) exit 20 ;;
esac
"#,
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", &profile)
            .env("CLAUDE_CONFIG_DIR", &profile)
            .env("XDG_STATE_HOME", &state)
            .env(
                "ANTHROPIC_CONFIG_DIR",
                workspace.path("unrelated-ant-profile"),
            )
            .env("NOA_ANT_FIXTURE_CALLS", &calls)
            .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
            .current_dir(&workspace.0);
        command
    };
    let login = command()
        .env("ANTHROPIC_PROFILE", "unrelated-profile")
        .env("ANTHROPIC_API_KEY", "unused-key-fixture")
        .env("ANTHROPIC_AUTH_TOKEN", "unused-token-fixture")
        .env("ANTHROPIC_IDENTITY_TOKEN", "unused-identity-fixture")
        .env("ANTHROPIC_BASE_URL", "https://unrelated.invalid/")
        .args([
            "auth",
            "login",
            "--console",
            "--no-browser",
            "--workspace-id",
            "wrkspc_fixture",
        ])
        .output()
        .unwrap();
    assert!(login.status.success(), "{}", text(&login).1);
    let console = state.join("noa-code/claude-console");
    assert_eq!(
        console.metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(!workspace.path("unrelated-ant-profile").exists());

    let status = || {
        let output = command().args(["auth", "status"]).output().unwrap();
        let document: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output.status.code(), document)
    };
    let (code, document) = status();
    assert_eq!(code, Some(0));
    assert_eq!(document["authMethod"], "oauth_token");
    let external = workspace.path("external-for-precedence");
    std::fs::create_dir_all(external.join("configs")).unwrap();
    std::fs::write(
        external.join("configs/default.json"),
        r#"{"authentication":{"type":"user_oauth"}}"#,
    )
    .unwrap();
    let ambient = command()
        .env("ANTHROPIC_CONFIG_DIR", &external)
        .args(["auth", "status", "--text"])
        .output()
        .unwrap();
    assert!(ambient.status.success(), "{}", text(&ambient).1);
    assert!(
        text(&ambient)
            .0
            .contains("Auth token: Claude Console (ant)")
    );
    let explicit = command()
        .env("ANTHROPIC_CONFIG_DIR", &external)
        .env("ANTHROPIC_PROFILE", "default")
        .args(["auth", "status", "--text"])
        .output()
        .unwrap();
    assert!(explicit.status.success(), "{}", text(&explicit).1);
    assert!(
        text(&explicit)
            .0
            .contains("Profile: default · Claude Console")
    );
    let named = command()
        .env("ANTHROPIC_PROFILE", "unrelated-profile")
        .args(["auth", "status"])
        .output()
        .unwrap();
    assert_eq!(named.status.code(), Some(1));
    let proxy = command()
        .env("ANTHROPIC_BASE_URL", "https://proxy.invalid/")
        .args(["auth", "status"])
        .output()
        .unwrap();
    assert_eq!(proxy.status.code(), Some(1));
    let proxy_prompt = command()
        .env("ANTHROPIC_BASE_URL", "https://proxy.invalid/")
        .args(["-p", "--model", "sonnet", "Require a proxy credential"])
        .output()
        .unwrap();
    assert!(!proxy_prompt.status.success());
    let bare = command()
        .args(["--bare", "auth", "status"])
        .output()
        .unwrap();
    assert_eq!(bare.status.code(), Some(1));

    let request = command()
        .args([
            "-p",
            "--model",
            "sonnet",
            "Try the Console credential source",
        ])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&request);
    let diagnostic = format!("{stdout}\n{stderr}");
    assert!(
        diagnostic.contains("Claude Console token unavailable"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("private-token-fixture"));
    assert!(!diagnostic.contains("private-diagnostic-fixture"));

    let id = "3e23ddd7-eed4-4470-a6fd-d828a7fcb927";
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--model",
            "sonnet",
            "Use the Console profile in a background worker",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let logs = command().args(["logs", id]).output().unwrap();
        let (stdout, stderr) = text(&logs);
        let diagnostic = format!("{stdout}\n{stderr}");
        if diagnostic.contains("Claude Console token unavailable") {
            assert!(!diagnostic.contains("private-token-fixture"));
            assert!(!diagnostic.contains("private-diagnostic-fixture"));
            break;
        }
        assert!(Instant::now() < deadline, "{diagnostic}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let stopped = command()
        .args(["daemon", "stop", "--any"])
        .output()
        .unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);

    let failed = command()
        .env("NOA_FAIL_LOGOUT", "1")
        .args(["auth", "logout"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert_eq!(status().0, Some(0));
    let logout = command().args(["auth", "logout"]).output().unwrap();
    assert!(logout.status.success(), "{}", text(&logout).1);
    assert_eq!(status().0, Some(1));
    let trace = std::fs::read_to_string(&calls).unwrap();
    let path = console.display();
    assert_eq!(
        trace.lines().collect::<Vec<_>>(),
        [
            format!(
                "auth login --profile noa-code --no-browser --workspace-id wrkspc_fixture|{path}"
            ),
            format!("auth print-credentials --profile noa-code --access-token|{path}"),
            format!("auth print-credentials --profile noa-code --access-token|{path}"),
            format!("auth logout --profile noa-code|{path}"),
            format!("auth logout --profile noa-code|{path}"),
        ]
    );
}

#[test]
fn auth_status_reports_exit_codes_and_credential_sources_without_running_helpers() {
    let workspace = Workspace::new();
    let profile = workspace.path("profile");
    let state = workspace.path("state");
    std::fs::create_dir(&profile).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &profile)
            .env("CLAUDE_CONFIG_DIR", &profile)
            .env("XDG_STATE_HOME", &state)
            .current_dir(&workspace.0);
        command
    };
    let missing = command().args(["auth", "status"]).output().unwrap();
    assert_eq!(missing.status.code(), Some(1), "{}", text(&missing).1);
    let report: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(report["loggedIn"], false);
    assert_eq!(report["authMethod"], "none");
    assert_eq!(report["apiProvider"], "firstParty");
    assert_eq!(report["configDirectory"], json!(profile));
    assert_eq!(
        report["projectsDirectory"],
        json!(state.join("noa-code/sessions"))
    );
    assert_eq!(report["loginExpiresAt"], Value::Null);

    let key = command()
        .env("ANTHROPIC_API_KEY", "api-key-fixture")
        .args(["auth", "status", "--json"])
        .output()
        .unwrap();
    assert!(key.status.success(), "{}", text(&key).1);
    let report: Value = serde_json::from_slice(&key.stdout).unwrap();
    assert_eq!(report["loggedIn"], true);
    assert_eq!(report["authMethod"], "api_key");
    assert_eq!(report["apiKeySource"], "ANTHROPIC_API_KEY");
    assert!(!text(&key).0.contains("api-key-fixture"));

    let bearer = command()
        .env("ANTHROPIC_API_KEY", "api-key-fixture")
        .env("ANTHROPIC_AUTH_TOKEN", "bearer-fixture")
        .args(["auth", "status", "--json"])
        .output()
        .unwrap();
    assert!(bearer.status.success(), "{}", text(&bearer).1);
    let report: Value = serde_json::from_slice(&bearer.stdout).unwrap();
    assert_eq!(report["authMethod"], "oauth_token");
    assert_eq!(report["apiKeySource"], "ANTHROPIC_API_KEY");
    assert!(!text(&bearer).0.contains("bearer-fixture"));

    let helper = command()
        .args([
            "--settings",
            r#"{"apiKeyHelper":"touch helper-ran; printf helper-token-fixture"}"#,
            "auth",
            "status",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(helper.status.success(), "{}", text(&helper).1);
    let report: Value = serde_json::from_slice(&helper.stdout).unwrap();
    assert_eq!(report["authMethod"], "api_key_helper");
    assert_eq!(report["apiKeySource"], "apiKeyHelper");
    assert!(!workspace.path("helper-ran").exists());
    assert!(!state.exists());

    let openai = command()
        .env("OPENAI_API_KEY", "openai-key-fixture")
        .args(["--provider", "openai", "auth", "status", "--json"])
        .output()
        .unwrap();
    assert!(openai.status.success(), "{}", text(&openai).1);
    let report: Value = serde_json::from_slice(&openai.stdout).unwrap();
    assert_eq!(report["apiProvider"], "openai");
    assert_eq!(report["apiKeySource"], "OPENAI_API_KEY");
    assert!(!text(&openai).0.contains("openai-key-fixture"));
}
