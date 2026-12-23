use std::fs;
use std::path::Path;
use std::time::Duration;

use noa_code_agent::InstructionSources;
use noa_code_anthropic::{CacheTtl, WebFetchTiming};
use serde_json::json;

use crate::settings::compaction::{CompactionWindow, token_count};
use crate::settings::*;

#[test]
fn web_fetch_timing_reads_launch_settings_and_requires_plain_digits() {
    let dir = noa_code_tools::tempdir().unwrap();
    let cwd = dir.path();
    let project = cwd.join(".claude");
    fs::create_dir(&project).unwrap();
    let file = project.join("settings.json");
    let managed = cwd.join("managed");
    fs::write(&file, r#"{"env":{"CLAUDE_CODE_WEBFETCH_DEADLINE_MS":"042","CLAUDE_CODE_WEBFETCH_CACHE_TTL_MS":"2700","CLAUDE_CODE_WEBFETCH_SILENCE_MS":"0"}}"#).unwrap();
    let load =
        || Settings::load_with_managed(cwd, None, InstructionSources::ALL, None, &managed).unwrap();
    let launched = load();
    let expected = WebFetchTiming {
        deadline_ms: Some(42),
        cache_ttl_ms: Some(2700),
        silence_ms: Some(0),
    };
    assert_eq!(launched.web_fetch_timing(), expected);
    fs::write(&file, r#"{"env":{"CLAUDE_CODE_WEBFETCH_DEADLINE_MS":"+42","CLAUDE_CODE_WEBFETCH_CACHE_TTL_MS":"2.7","CLAUDE_CODE_WEBFETCH_SILENCE_MS":"-1"}}"#).unwrap();
    assert_eq!(launched.web_fetch_timing(), expected);
    assert_eq!(load().web_fetch_timing(), WebFetchTiming::default());
}

#[test]
fn compaction_window_accepts_cli_shorthand_and_rejects_out_of_range_values() {
    for (input, window) in [
        ("auto", CompactionWindow::Auto),
        ("200", CompactionWindow::Tokens(200_000)),
        ("500k", CompactionWindow::Tokens(500_000)),
        ("1.5M", CompactionWindow::Tokens(1_500_000)),
        ("100000", CompactionWindow::Tokens(100_000)),
    ] {
        assert_eq!(input.parse(), Ok(window));
    }
    for input in ["", "99k", "1001", "-1M", "1e6", "5M tokens"] {
        assert!(input.parse::<CompactionWindow>().is_err());
    }
    assert_eq!(token_count("200", false), Some(200));
}

#[test]
fn the_highest_boolean_auto_compact_setting_controls_eligibility() {
    let mut settings = Settings::default();
    let cwd = Path::new("/work");
    for layer in [
        json!({"autoCompactEnabled": true}),
        json!({"autoCompactEnabled": false}),
        json!({"autoCompactEnabled": "true"}),
    ] {
        settings
            .push(cwd, cwd, false, layer.as_object().unwrap().clone(), "test")
            .unwrap();
    }
    assert!(!settings.auto_compaction_enabled());
}

#[test]
fn bash_responses_default_on_and_follow_settings_precedence() {
    let mut settings = Settings::default();
    let cwd = Path::new("/work");
    assert!(settings.respond_to_bash_commands());
    for (value, repo, enabled) in [(false, true, false), (true, false, true)] {
        settings
            .push(
                cwd,
                cwd,
                repo,
                json!({"respondToBashCommands": value})
                    .as_object()
                    .unwrap()
                    .clone(),
                "test",
            )
            .unwrap();
        assert_eq!(settings.respond_to_bash_commands(), enabled);
    }
}

#[tokio::test]
async fn the_last_perforce_setting_controls_file_changes() {
    use std::os::unix::fs::PermissionsExt;

    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let path = cwd.join("fixture.txt");
    let cx = noa_code_core::ToolContext { cwd: cwd.clone() };
    for (user, project, is_error, expected) in
        [("0", "1", true, "before"), ("1", "0", false, "after")]
    {
        std::fs::write(&path, "before").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        let mut settings = Settings::default();
        for (value, repo) in [(user, false), (project, true)] {
            settings
                .push(
                    &cwd,
                    &cwd,
                    repo,
                    json!({"env":{(PERFORCE_MODE):value}})
                        .as_object()
                        .unwrap()
                        .clone(),
                    "test",
                )
                .unwrap();
        }
        let (mode, _) = settings
            .configure_permissions(&cwd, None, None, None, &[])
            .unwrap();
        let tools = noa_code_tools::default_tools_with_permissions(
            mode,
            |_| false,
            noa_code_tools::ProtectedPaths::default(),
            settings.permissions,
        );
        let write = tools
            .iter()
            .find(|tool| tool.spec().name == "write")
            .unwrap();
        let result = write.run(json!({"path":path,"content":"after"}), &cx).await;
        assert_eq!(result.is_error, is_error, "{}", result.content);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o444
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
}

#[test]
fn the_shell_head_start_setting_turns_off_only_for_one() {
    let cwd = Path::new("/work");
    for (value, enabled) in [(Some("1"), false), (Some("0"), true), (None, true)] {
        let mut settings = Settings::default();
        if let Some(value) = value {
            settings
                .push(
                    cwd,
                    cwd,
                    false,
                    json!({"env":{(DISABLE_SHELL_HEAD_START):value}})
                        .as_object()
                        .unwrap()
                        .clone(),
                    "test",
                )
                .unwrap();
        }
        settings
            .configure_permissions(cwd, None, None, None, &[])
            .unwrap();
        assert_eq!(
            settings.permissions.shell_head_start(),
            enabled,
            "{value:?}"
        );
        assert!(settings.permissions.shell_snapshot().is_some());
    }
}

#[test]
fn background_bash_limits_follow_input_mode_and_allow_increases() {
    let cwd = Path::new("/work");
    let mut settings = Settings::default();
    for (default, max, text, stream, cap) in [
        (1, 1, 600_000, 1_800_000, 7_200_000),
        (8_000_000, 1, 8_000_000, 8_000_000, 8_000_000),
        (1, 9_000_000, 600_000, 1_800_000, 9_000_000),
    ] {
        settings
            .push(
                cwd,
                cwd,
                false,
                json!({"env":{
                    "BASH_DEFAULT_TIMEOUT_MS":default.to_string(),
                    "BASH_MAX_TIMEOUT_MS":max.to_string(),
                }})
                .as_object()
                .unwrap()
                .clone(),
                "test",
            )
            .unwrap();
        let text_limits = settings.background_bash_limits(false);
        let stream_limits = settings.background_bash_limits(true);
        assert_eq!(text_limits.default.as_millis(), text);
        assert_eq!(stream_limits.default.as_millis(), stream);
        assert_eq!(text_limits.max.as_millis(), cap);
        assert_eq!(stream_limits.max.as_millis(), cap);
    }
}

#[test]
fn teammate_mode_uses_the_highest_settings_layer() {
    use crate::team_panes::Mode;

    let mut settings = Settings::default();
    assert_eq!(settings.teammate_mode().unwrap(), Mode::InProcess);
    settings
        .layers
        .push(json!({"teammateMode":"tmux"}).as_object().unwrap().clone());
    settings.layers.push(Map::new());
    assert_eq!(settings.teammate_mode().unwrap(), Mode::Tmux);
    settings.layers.push(
        json!({"teammateMode":"iterm2"})
            .as_object()
            .unwrap()
            .clone(),
    );
    assert_eq!(settings.teammate_mode().unwrap(), Mode::Iterm2);
    settings.layers.push(
        json!({"teammateMode":"unknown"})
            .as_object()
            .unwrap()
            .clone(),
    );
    assert!(settings.teammate_mode().is_err());
}

#[test]
fn agent_teams_require_opt_in_and_background_tasks() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    for (teams, disable_background, expected) in
        [("1", "0", true), ("0", "0", false), ("1", "1", false)]
    {
        let mut settings = Settings::default();
        let layer = json!({"env":{
            (EXPERIMENTAL_AGENT_TEAMS): teams,
            (DISABLE_BACKGROUND_TASKS): disable_background
        }});
        settings
            .push(cwd, cwd, false, layer.as_object().unwrap().clone(), "test")
            .unwrap();
        assert_eq!(settings.agent_teams_enabled(), expected);
    }
}

#[test]
fn synchronous_plugin_install_uses_process_and_personal_settings() {
    let cwd = Path::new("/work");
    for (personal, process_value, expected) in [
        (false, None, false),
        (true, None, true),
        (true, Some("0"), false),
        (false, Some("1"), true),
        (true, Some("true"), false),
    ] {
        let mut settings = Settings::default();
        let layer = json!({"env":{(SYNC_PLUGIN_INSTALL):"1"}});
        settings
            .push(
                cwd,
                cwd,
                !personal,
                layer.as_object().unwrap().clone(),
                "test",
            )
            .unwrap();
        assert_eq!(settings.sync_plugin_install_from(process_value), expected);
    }
}

#[test]
fn network_and_retry_options_read_the_settings_environment() {
    let cwd = Path::new("/work");
    let mut settings = Settings::default();
    let layer = json!({"env":{
        "API_TIMEOUT_MS":"2e3",
        "CLAUDE_ENABLE_STREAM_WATCHDOG":"0",
        "CLAUDE_CODE_MAX_RETRIES":"7",
    }});
    settings
        .push(cwd, cwd, false, layer.as_object().unwrap().clone(), "test")
        .unwrap();
    let values = crate::providers::network_environment_values(Some(&settings));
    let timeouts =
        noa_code_anthropic::NetworkOptions::from_lookup(|name| values.get(name).cloned())
            .timeouts
            .resolve(noa_code_anthropic::Connection::Direct, 0);
    assert_eq!(timeouts.headers, Some(Duration::from_secs(2)));
    assert_eq!(timeouts.event_idle, None);
    let retry = crate::runtime::configured_retry(|name| settings.model_environment(name));
    assert_eq!(retry.attempts, 8);
}

#[test]
fn transport_variables_respect_their_settings_scopes() {
    let cwd = Path::new("/work");
    let layer = json!({"env":{
        "CLAUDE_CODE_CERT_STORE":"bundled",
        "CLAUDE_CODE_DISABLE_RESPONSE_COMPRESSION":"1",
        "CLAUDE_CODE_GZIP_REQUEST_BODIES":"0",
    }});
    let options = |repo_settings| {
        let mut settings = Settings::default();
        settings
            .push(
                cwd,
                cwd,
                repo_settings,
                layer.as_object().unwrap().clone(),
                "test",
            )
            .unwrap();
        let values = crate::providers::network_environment_values(Some(&settings));
        noa_code_anthropic::NetworkOptions::from_lookup(|name| values.get(name).cloned())
    };
    let personal = options(false);
    assert_eq!(
        personal.cert_store,
        noa_code_anthropic::CertStore::parse("bundled")
    );
    assert!(personal.uncompressed_responses);
    assert!(!personal.gzip_request_bodies);
    let project = options(true);
    assert_eq!(project.cert_store, noa_code_anthropic::CertStore::default());
    assert!(!project.uncompressed_responses);
    assert!(!project.gzip_request_bodies);
}

#[test]
fn removed_opus_fast_mode_variables_change_nothing() {
    let cwd = Path::new("/work");
    let mut settings = Settings::default();
    let layer = json!({"env":{
        "CLAUDE_CODE_ENABLE_OPUS_4_7_FAST_MODE":"1",
        "CLAUDE_CODE_OPUS_4_6_FAST_MODE_OVERRIDE":"1",
    }});
    settings
        .push(cwd, cwd, false, layer.as_object().unwrap().clone(), "test")
        .unwrap();
    assert!(!settings.fast_mode_disabled_by_env());
    assert!(!noa_code_anthropic::supports_fast_mode("claude-opus-4-6"));
    assert!(!noa_code_anthropic::supports_fast_mode("claude-opus-4-7"));
    assert!(noa_code_anthropic::supports_fast_mode("claude-opus-5-5"));
}

#[test]
fn cost_warnings_and_structured_attempts_read_the_settings_environment() {
    let cwd = Path::new("/work");
    let mut settings = Settings::default();
    assert!(!settings.cost_warnings_disabled());
    assert_eq!(settings.structured_output_attempts(), 5);
    let layer = json!({"env":{
        (DISABLE_COST_WARNINGS):"1",
        (MAX_STRUCTURED_OUTPUT_RETRIES):"3",
    }});
    settings
        .push(cwd, cwd, true, layer.as_object().unwrap().clone(), "test")
        .unwrap();
    assert!(settings.cost_warnings_disabled());
    assert_eq!(settings.structured_output_attempts(), 3);
}

#[test]
fn the_deprecated_bedrock_hour_cache_switch_requests_the_hour_ttl() {
    let cwd = Path::new("/work");
    let mut settings = Settings::default();
    assert!(settings.prompt_cache_ttl() == CacheTtl::FiveMinutes);
    let layer = json!({"env":{(ENABLE_HOUR_CACHE_BEDROCK):"1"}});
    settings
        .push(cwd, cwd, false, layer.as_object().unwrap().clone(), "test")
        .unwrap();
    assert!(settings.prompt_cache_ttl() == CacheTtl::OneHour);
    assert!(settings.subagent_prompt_cache_ttl() == CacheTtl::OneHour);
    let layer = json!({"env":{(PROMPT_CACHE_TTL_ENV):"5m"}});
    settings
        .push(cwd, cwd, false, layer.as_object().unwrap().clone(), "test")
        .unwrap();
    assert!(settings.prompt_cache_ttl() == CacheTtl::FiveMinutes);
}

#[test]
fn request_feature_switches_read_the_project_settings_environment() {
    let cwd = Path::new("/work");
    let mut settings = Settings::default();
    let layer = json!({"env":{
        "CLAUDE_CODE_ALWAYS_ENABLE_EFFORT":"1",
        "CLAUDE_CODE_DISABLE_BEDROCK_CONTENT_TYPE_DEFAULT":"1",
        "CLAUDE_CODE_DISABLE_BEDROCK_CONTENT_TYPE_GUARD":"1",
        "CLAUDE_CODE_DISABLE_REPLAYED_THINKING_PROBE":"1",
        "CLAUDE_CODE_ENABLE_FINE_GRAINED_TOOL_STREAMING":"0",
        "DISABLE_INTERLEAVED_THINKING":"1",
        "CLAUDE_ENABLE_BYTE_WATCHDOG_BEDROCK":"1",
    }});
    settings
        .push(cwd, cwd, true, layer.as_object().unwrap().clone(), "test")
        .unwrap();
    let values = crate::providers::network_environment_values(Some(&settings));
    let options = noa_code_anthropic::NetworkOptions::from_lookup(|name| values.get(name).cloned());
    assert_eq!(
        options.features,
        noa_code_anthropic::RequestFeatures {
            always_effort: true,
            header_less_bedrock_as_sse: true,
            skip_bedrock_content_type_guard: true,
            skip_replayed_thinking_probe: true,
            fine_grained_tool_streaming: Some(false),
            skip_interleaved_thinking: true,
        }
    );
    let bedrock = options
        .timeouts
        .resolve(noa_code_anthropic::Connection::Bedrock, 0);
    assert!(bedrock.byte_idle.is_some());
}

#[test]
fn synchronous_plugin_install_timeout_reads_personal_settings_only() {
    let cwd = Path::new("/work");
    for (repository, expected) in [(false, Some(Duration::from_secs(2))), (true, None)] {
        let mut settings = Settings::default();
        let layer = json!({"env":{(SYNC_PLUGIN_INSTALL_TIMEOUT):"2e3"}});
        settings
            .push(
                cwd,
                cwd,
                repository,
                layer.as_object().unwrap().clone(),
                "test",
            )
            .unwrap();
        assert_eq!(settings.sync_plugin_install_timeout(), expected);
    }
}

#[test]
fn project_env_cannot_override_the_file_mention_switch() {
    let cwd = Path::new("/work");
    let mut settings = Settings::default();
    for (source, repository, value) in [("personal", false, "1"), ("project", true, "0")] {
        let layer = json!({"env":{(DISABLE_FILE_MENTIONS):value}});
        settings
            .push(
                cwd,
                cwd,
                repository,
                layer.as_object().unwrap().clone(),
                source,
            )
            .unwrap();
    }
    assert_eq!(
        settings.configured_environment(DISABLE_FILE_MENTIONS),
        Some("1")
    );
}

#[test]
fn the_attachments_switch_disables_file_mentions_from_personal_env_only() {
    let cwd = Path::new("/work");
    let mut personal = Settings::default();
    let layer = json!({"env":{(DISABLE_ATTACHMENTS):"1"}});
    personal
        .push(
            cwd,
            cwd,
            false,
            layer.as_object().unwrap().clone(),
            "personal",
        )
        .unwrap();
    assert!(personal.file_mentions_disabled());

    let mut project = Settings::default();
    project
        .push(
            cwd,
            cwd,
            true,
            layer.as_object().unwrap().clone(),
            "project",
        )
        .unwrap();
    assert!(!project.file_mentions_disabled());
}

#[test]
fn print_background_ceiling_accepts_milliseconds_and_zero_disables_it() {
    let cwd = Path::new("/work");
    for (value, expected) in [("250", Some(250)), ("0", None), ("-1", Some(600_000))] {
        let mut settings = Settings::default();
        let layer = json!({"env":{(PRINT_BG_WAIT_CEILING_MS):value}});
        settings
            .push(cwd, cwd, false, layer.as_object().unwrap().clone(), "test")
            .unwrap();
        assert_eq!(
            settings
                .print_background_ceiling()
                .map(|duration| duration.as_millis()),
            expected,
        );
    }
}

#[test]
fn interrupted_turn_resume_honors_opt_in_age_limit_and_continuation_text() {
    let cwd = Path::new("/work");
    for (enabled, age, text, expected) in [
        ("0", "0", "resume it", None),
        ("1", "0", "resume it", Some("resume it")),
        ("1", "0", "", Some("Continue from where you left off.")),
        ("1", "1", "resume it", None),
        ("1", "-5", "resume it", None),
        ("1", "bad", "resume it", None),
    ] {
        let mut settings = Settings::default();
        let layer = json!({"env":{
            (RESUME_INTERRUPTED_TURN): enabled,
            (RESUME_INTERRUPTED_TURN_MAX_AGE_MS): age,
            (RESUME_PROMPT): text,
        }});
        settings
            .push(cwd, cwd, false, layer.as_object().unwrap().clone(), "test")
            .unwrap();
        assert_eq!(
            settings.interrupted_turn_resume_prompt(0).as_deref(),
            expected
        );
    }
}
