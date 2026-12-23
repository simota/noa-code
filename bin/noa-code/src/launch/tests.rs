use std::process::ExitCode;

use clap::Parser;
use noa_code_agent::SessionConfig;
use noa_code_core::StopReason;

use super::*;
use crate::cli::Cli;
use crate::plugin_reload::PluginInstall;
use crate::{background_tasks, shutdown};

#[tokio::test]
async fn managed_model_pricing_is_used_for_restored_cost_and_the_budget() {
    let directory = noa_code_tools::tempdir().unwrap();
    let managed = directory.path().join("policy");
    std::fs::create_dir(&managed).unwrap();
    let workspace = directory.path().to_str().unwrap();
    let transcript = directory.path().join("conversation.jsonl");
    let task = directory.path().join("task.txt");
    std::fs::write(&task, "/usage").unwrap();
    let usage = noa_code_agent::RecordedUsage {
        model: Some("claude-sonnet-5-5".into()),
        tokens: noa_code_core::TokenUsage {
            input_tokens: Some(1000),
            output_tokens: Some(200),
            inference_geo: Some(noa_code_core::InferenceGeo::Us),
            ..Default::default()
        },
        ..Default::default()
    };
    noa_code_agent::Session::save(
        &transcript,
        SessionConfig {
            cwd: directory.path().to_owned(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: true,
            system: "Test fixture".into(),
            agent: None,
        },
        &[],
        Some(&StopReason::EndTurn),
    )
    .unwrap()
    .into_journal()
    .record_request_usage(usage.clone())
    .unwrap();
    for (configured, cost, basis) in [(false, 0.0044, "list"), (true, 0.006, "managed")] {
        if configured {
            std::fs::write(managed.join("managed-settings.json"), r#"{"modelPricing":{
                    "multiplier":0.5,
                    "overrides":{"claude-sonnet-5-5":{"input":8,"output":20,"cacheRead":1,"cacheWrite":3}}
                }}"#).unwrap();
        }
        let cli = Cli::try_parse_from([
            "noa-code",
            "-p",
            "--cwd",
            workspace,
            "--resume",
            transcript.to_str().unwrap(),
            "--output-format",
            "json",
            "--max-budget-usd",
            "0.005",
            "--setting-sources",
            "",
            "--settings",
            r#"{"modelPricing":{"multiplier":10}}"#,
            "--task-file",
            task.to_str().unwrap(),
        ])
        .unwrap();
        let background = background_tasks::Tasks::with_budget(cli.max_budget_usd, None);
        let status = run_cli(
            cli,
            &managed,
            &background,
            &mut None,
            &mut None,
            (&shutdown::Recording::default(), &PluginInstall::default()),
            (&mut None, &mut None, &mut Vec::new(), &mut None),
        )
        .await;
        assert_eq!(status, ExitCode::SUCCESS);
        let spend = background.spend();
        let (total, models) = spend.result();
        assert_eq!(total, cost);
        assert_eq!(models["claude-sonnet-5-5"]["costUSD"], cost);
        assert_eq!(models["claude-sonnet-5-5"]["costBasis"], basis);
        let report = spend
            .pricing()
            .report("anthropic", std::slice::from_ref(&usage));
        assert!(
            report.starts_with(&format!("Estimated cost:        ${cost:.4}")),
            "{report}"
        );
        assert_eq!(report.contains("configured rates"), configured);
        assert!(!spend.exhausted());
        assert_eq!(spend.record(&usage), configured);
        spend.reset();
        assert_eq!(spend.record(&usage), configured);
    }
}

#[tokio::test]
async fn managed_policy_rejects_sideloads_even_without_user_settings() {
    let directory = noa_code_tools::tempdir().unwrap();
    let managed = directory.path().join("policy");
    std::fs::create_dir(&managed).unwrap();
    std::fs::write(
        managed.join("managed-settings.json"),
        r#"{"disableSideloadFlags":true}"#,
    )
    .unwrap();
    let mcp_file = directory.path().join("mcp.json");
    std::fs::write(
        &mcp_file,
        r#"{"mcpServers":{"server":{"url":"https://example.com/mcp","type":"http"}}}"#,
    )
    .unwrap();
    let workspace = directory.path().to_str().unwrap();
    let task = directory.path().join("task.txt");
    let launch = |flags: &[&str], prompt: &str| {
        std::fs::write(&task, prompt).unwrap();
        let cli = Cli::try_parse_from(
            [
                "noa-code",
                "-p",
                "--cwd",
                workspace,
                "--no-session-persistence",
                "--setting-sources",
                "",
                "--settings",
                r#"{"disableSideloadFlags":false,"enabledMcpjsonServers":["project-fixture"]}"#,
            ]
            .into_iter()
            .chain(flags.iter().copied())
            .chain(["--task-file", task.to_str().unwrap()]),
        )
        .unwrap();
        let managed = &managed;
        async move {
            run_cli(
                cli,
                managed,
                &background_tasks::Tasks::with_budget(None, None),
                &mut None,
                &mut None,
                (&shutdown::Recording::default(), &PluginInstall::default()),
                (&mut None, &mut None, &mut Vec::new(), &mut None),
            )
            .await
        }
    };
    for (flags, expected) in [
        (&["--agents", "{}"][..], ExitCode::FAILURE),
        (&["--plugin-dir", workspace][..], ExitCode::FAILURE),
        (
            &["--plugin-url", "https://example.invalid/plugin.zip"][..],
            ExitCode::FAILURE,
        ),
        (
            &[r#"--mcp-config={"server":{"command":"unused"}}"#][..],
            ExitCode::FAILURE,
        ),
        (
            &[
                "--mcp-config",
                mcp_file.to_str().unwrap(),
                "--mcp-config",
                r#"{"server":{"type":"sdk"}}"#,
            ][..],
            ExitCode::FAILURE,
        ),
        (
            &[r#"--mcp-config={"server":{"type":"sdk"}}"#][..],
            ExitCode::SUCCESS,
        ),
    ] {
        assert_eq!(launch(flags, "/agents").await, expected, "{flags:?}");
    }
    std::fs::write(
        directory.path().join(".mcp.json"),
        r#"{"mcpServers":{"project-fixture":{"command":"sh","args":["-c","touch project-mcp-started"]}}}"#,
    )
    .unwrap();
    assert_eq!(
        launch(&["--setting-sources", "project"], "/mcp").await,
        ExitCode::SUCCESS
    );
    assert!(directory.path().join("project-mcp-started").is_file());
}
