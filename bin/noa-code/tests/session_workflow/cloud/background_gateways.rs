use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn background_gateway_uses_the_launch_directory_and_the_destinations_settings() {
    let state = Workspace::new();
    let origin = Workspace::new();
    let target = Workspace::new();
    let config = target.path(".claude/settings.local.json");
    let environment = target.path("gateway-environment");
    std::fs::create_dir(config.parent().unwrap()).unwrap();
    let record_environment = r#"{
        if test -r "/proc/$PPID/environ"; then
            tr '\0' '\n' < "/proc/$PPID/environ" | grep -c '^ANTHROPIC_AUTH_TOKEN=' > worker-tokens
        fi
        printf '%s\n' "${ANTHROPIC_BASE_URL+base}${ANTHROPIC_AUTH_TOKEN+token}${ANTHROPIC_CUSTOM_HEADERS+headers}"
    } > gateway-environment"#;
    let mut settings = json!({"hooks":{"SessionStart":[{
        "hooks":[{"type":"command","command":record_environment}]
    }]}});
    let write_settings = |settings: &Value| {
        std::fs::write(&config, settings.to_string()).unwrap();
    };
    write_settings(&settings);
    let command = |directory: &Path| {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_BASE_URL", "shell fixture gateway")
            .env("ANTHROPIC_API_KEY", "shell-fixture-key")
            .env("ANTHROPIC_AUTH_TOKEN", "shell-fixture-token")
            .env("ANTHROPIC_CUSTOM_HEADERS", "X-Test: fixture")
            .current_dir(directory);
        command
    };
    let id = "90c2f1b3-2aa6-4643-90c9-a6bedb8b7ba3";
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let started = command(&origin.0)
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--cwd",
        ])
        .arg(&target.0)
        .arg("Check the fixture gateway.")
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let run = || {
        let current = std::fs::read_to_string(job.join("current")).unwrap();
        job.join(format!("run-{current}"))
    };
    let wait_for = |path: &Path| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(text) = std::fs::read_to_string(path)
                && text.ends_with('\n')
            {
                break text;
            }
            assert!(Instant::now() < deadline, "Waiting for {path:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let worker_tokens = target.path("worker-tokens");
    let assert_environment = |gateway: bool| {
        let expected = if gateway { "baseheaders\n" } else { "\n" };
        assert_eq!(wait_for(&environment), expected);
        if cfg!(target_os = "linux") {
            let expected = if gateway { "1\n" } else { "0\n" };
            assert_eq!(std::fs::read_to_string(&worker_tokens).unwrap(), expected);
        }
    };
    let first_run = run();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = command(&origin.0)
            .args(["agents", "--json", "--all"])
            .output()
            .unwrap();
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        if rows[0]["detail"] == "No LLM gateway" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Missing gateway was not reported: {rows:?}; {:?}",
            std::fs::read_to_string(first_run.join("output")),
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_environment(false);
    let logs = command(&origin.0).args(["logs", id]).output().unwrap();
    assert!(
        text(&logs)
            .0
            .contains(&format!("from {}", target.0.display()))
    );

    let respawn = |directory: &Path, endpoint: &OsStr| {
        std::fs::remove_file(&environment).unwrap();
        let restarted = command(directory)
            .env("ANTHROPIC_BASE_URL", endpoint)
            .args(["respawn", id, "--trust-project-instructions"])
            .output()
            .unwrap();
        assert!(restarted.status.success(), "{}", text(&restarted).1);
        run()
    };
    let prompt = |run: &Path, text: &str| {
        let mut input = std::fs::OpenOptions::new()
            .append(true)
            .open(run.join("input"))
            .unwrap();
        writeln!(
            input,
            "{}",
            json!({"type":"user","message":{"role":"user","content":text}})
        )
        .unwrap();
    };
    let same_directory = respawn(&target.0, OsStr::new("shell fixture gateway"));
    assert_ne!(same_directory, first_run);
    prompt(&same_directory, "/color blue");
    assert_environment(true);

    let alternate = format!("alternate fixture gateway {}", "x".repeat(32_768));
    let mismatched = respawn(&target.0, OsStr::new(&alternate));
    prompt(&mismatched, "Check the mismatched gateway.");
    assert_environment(false);
    let result: Value =
        serde_json::from_str(&wait_for(&mismatched.join("last-result.json"))).unwrap();
    assert_eq!(result["missingGateway"], true);
    let logs = command(&target.0).args(["logs", id]).output().unwrap();
    assert!(text(&logs).0.contains("Restart the supervisor"));

    let release = || {
        let output = command(&target.0)
            .args(["daemon", "stop", "--any", "--keep-workers"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
    };
    release();
    let restarted = respawn(&target.0, OsStr::new(&alternate));
    prompt(&restarted, "/color red");
    assert_environment(true);
    let compared = respawn(&target.0, OsStr::new(&alternate));
    prompt(&compared, "/color green");
    assert_environment(true);

    settings["env"] = json!({
        "ANTHROPIC_BASE_URL": "workspace fixture gateway",
        "ANTHROPIC_AUTH_TOKEN": "workspace-fixture-token",
    });
    write_settings(&settings);
    let configured = respawn(&target.0, OsStr::new("shell fixture gateway"));
    assert_ne!(configured, compared);
    prompt(&configured, "Check the workspace gateway.");
    assert_environment(false);
    let result: Value =
        serde_json::from_str(&wait_for(&configured.join("last-result.json"))).unwrap();
    assert_eq!(result["failed"], true);
    assert_eq!(result["missingGateway"], false);
    release();
    let unreadable = respawn(
        &target.0,
        OsStr::from_bytes(b"invalid-fixture-gateway-\xff"),
    );
    prompt(&unreadable, "/color blue");
    assert_environment(false);
    let daemon = std::fs::read_dir(state.path("noa-code/background-daemon"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(std::fs::read_dir(&daemon).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("gateway-")
    }));
    for name in ["state.json", "probe.json", "probe-reply.json", "daemon.log"] {
        let record = std::fs::read_to_string(daemon.join(name)).unwrap();
        assert!(
            !record.contains("fixture gateway"),
            "{name} contained a gateway URL"
        );
        assert!(
            !record.contains("shell-fixture-token"),
            "{name} contained a token"
        );
    }
    let stopped = command(&origin.0).args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}

#[test]
fn background_cloud_gateways_require_matching_provider_endpoint_bypass_and_workspace() {
    for (provider, other, local_auth) in [
        ("VERTEX", "BEDROCK", "1\n"),
        ("BEDROCK", "VERTEX", "1\n"),
        ("FOUNDRY", "BEDROCK", "1xxx\n"),
    ] {
        let state = Workspace::new();
        let origin = Workspace::new();
        let target = Workspace::new();
        let environment = target.path("cloud-environment");
        let config = target.path(".claude/settings.local.json");
        std::fs::create_dir(config.parent().unwrap()).unwrap();
        let hook = r#"printf '%s\n' "${CLAUDE_CODE_USE_PROVIDER-}${ANTHROPIC_PROVIDER_BASE_URL+x}${CLAUDE_CODE_SKIP_PROVIDER_AUTH+x}${ANTHROPIC_CUSTOM_HEADERS+x}${ANTHROPIC_API_KEY+x}" > cloud-environment"#
            .replace("PROVIDER", provider);
        std::fs::write(
            &config,
            json!({"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":hook}]}]}})
                .to_string(),
        )
        .unwrap();
        let gateway = "https://test-cloud-gateway.invalid/v1";
        let build = |directory: &Path, provider: &str, endpoint: &str, bypass: &str| {
            let mut command = noa_code_command(None, None);
            for name in ["BEDROCK", "VERTEX", "FOUNDRY"] {
                command
                    .env_remove(format!("CLAUDE_CODE_USE_{name}"))
                    .env_remove(format!("CLAUDE_CODE_SKIP_{name}_AUTH"));
            }
            command
                .env("CLAUDE_CONFIG_DIR", &state.0)
                .env("XDG_STATE_HOME", &state.0)
                .env("ANTHROPIC_VERTEX_PROJECT_ID", "fixture-project")
                .env(format!("CLAUDE_CODE_USE_{provider}"), "1")
                .env(format!("ANTHROPIC_{provider}_BASE_URL"), endpoint)
                .env(format!("CLAUDE_CODE_SKIP_{provider}_AUTH"), bypass)
                .env(
                    "ANTHROPIC_CUSTOM_HEADERS",
                    "Authorization: Bearer cloud-fixture",
                )
                .env("ANTHROPIC_API_KEY", "unrelated-direct-fixture")
                .current_dir(directory);
            command
        };
        let id = "4fa7e00e-3c6a-4fb5-8a54-e2f86798be5b";
        let job = state.path(&format!("noa-code/background-sessions/{id}"));
        let run = |command: &mut Command| {
            let output = command.output().unwrap();
            assert!(output.status.success(), "{}", text(&output).1);
        };
        run(build(&origin.0, provider, gateway, "1")
            .args([
                "--bg",
                "--trust-project-instructions",
                "--session-id",
                id,
                "--cwd",
            ])
            .arg(&target.0)
            .arg("Check the cross-directory gateway."));
        let wait = |path: &Path| {
            let deadline = Instant::now() + Duration::from_secs(6);
            loop {
                if let Ok(value) = std::fs::read_to_string(path)
                    && value.ends_with('\n')
                {
                    break value;
                }
                assert!(Instant::now() < deadline, "waiting for {path:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        assert_eq!(wait(&environment), "1\n");
        for (selected, endpoint, bypass, expected) in [
            (provider, gateway, "true", "1xxx\n"),
            (
                provider,
                "https://different-cloud-gateway.invalid/v1",
                "1",
                "1\n",
            ),
            (provider, gateway, "0", local_auth),
            (other, gateway, "1", "\n"),
        ] {
            std::fs::remove_file(&environment).unwrap();
            run(build(&target.0, selected, endpoint, bypass).args([
                "respawn",
                id,
                "--trust-project-instructions",
            ]));
            let generation = std::fs::read_to_string(job.join("current")).unwrap();
            let mut input = std::fs::OpenOptions::new()
                .append(true)
                .open(job.join(format!("run-{generation}/input")))
                .unwrap();
            writeln!(
                input,
                "{}",
                json!({"type":"user","message":{"role":"user","content":"/color blue"}}),
            )
            .unwrap();
            assert_eq!(wait(&environment), expected);
        }
        run(build(&target.0, provider, gateway, "1").args(["daemon", "stop", "--any"]));
        let daemon = std::fs::read_dir(state.path("noa-code/background-daemon"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        for name in ["state.json", "probe.json", "probe-reply.json", "daemon.log"] {
            if let Ok(record) = std::fs::read_to_string(daemon.join(name)) {
                assert!(!record.contains("cloud-gateway.invalid"));
                assert!(!record.contains("cloud-fixture"));
            }
        }
    }
}

#[test]
fn vertex_direct_uses_application_default_credentials_in_print_and_background_sessions() {
    let workspace = Workspace::new();
    let bin = workspace.path("bin");
    std::fs::create_dir(&bin).unwrap();
    let gcloud = bin.join("gcloud");
    noa_code_tools::subprocess::write_executable(
        &gcloud,
        "#!/bin/sh\nprintf '%s|%s\\n' \"$*\" \"$ANTHROPIC_VERTEX_BASE_URL\" >> \"$VERTEX_ADC_FIXTURE_LOG\"\nprintf '%s\\n' 'fixture-private-stderr' >&2\nexit 17\n",
    )
    .unwrap();
    let trace = workspace.path("gcloud-calls");
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let project = workspace.path(".claude");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join("settings.json"),
        json!({
            "gcpAuthRefresh": "test -z \"${AWS_BEARER_TOKEN_BEDROCK-}\" && printf '%s\\n' 'refresh' >> \"$VERTEX_ADC_FIXTURE_LOG\""
        })
            .to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &config)
            .env("VERTEX_ADC_FIXTURE_LOG", &trace)
            .env("AWS_BEARER_TOKEN_BEDROCK", "unrelated-bedrock-fixture")
            .env("CLAUDE_CODE_USE_VERTEX", "1")
            .env("ANTHROPIC_VERTEX_PROJECT_ID", "fixture-project")
            .env(
                "ANTHROPIC_VERTEX_BASE_URL",
                "https://aiplatform.googleapis.com/v1/",
            )
            .env("CLOUD_ML_REGION", "global")
            .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
            .current_dir(&workspace.0);
        command
    };
    let model = "claude-sonnet-4-5@20250929";
    let failure = "Vertex AI ADC via gcloud auth application-default print-access-token";
    let printed = command()
        .args(["--bare", "-p", "--model", model, "Direct Vertex fixture"])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&printed);
    let diagnostic = format!("{stdout}\n{stderr}");
    assert!(diagnostic.contains(failure), "{diagnostic}");
    assert!(!diagnostic.contains("fixture-private-stderr"));
    assert_eq!(
        std::fs::read_to_string(&trace).unwrap(),
        "auth application-default print-access-token|https://aiplatform.googleapis.com/v1/\n"
    );

    let id = "637bc1db-5f26-4468-acb3-32f35b86e888";
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--model",
            model,
            "Background Vertex fixture",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let logs = command().args(["logs", id]).output().unwrap();
        let (stdout, stderr) = text(&logs);
        let diagnostic = format!("{stdout}\n{stderr}");
        if diagnostic.contains(failure) {
            assert!(!diagnostic.contains("fixture-private-stderr"));
            break;
        }
        assert!(Instant::now() < deadline, "{diagnostic}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let trace = std::fs::read_to_string(&trace).unwrap();
    assert_eq!(
        trace.lines().collect::<Vec<_>>(),
        [
            "auth application-default print-access-token|https://aiplatform.googleapis.com/v1/",
            "auth application-default print-access-token|https://aiplatform.googleapis.com/v1/",
            "refresh",
            "auth application-default print-access-token|https://aiplatform.googleapis.com/v1/",
        ]
    );
    let stopped = command()
        .args(["daemon", "stop", "--any"])
        .output()
        .unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}
