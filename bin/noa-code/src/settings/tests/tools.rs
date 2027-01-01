use std::ffi::{OsStr, OsString};
use std::fs;

use noa_code_agent::InstructionSources;
use serde_json::json;

use crate::settings::global_config::disable_bg_stable_path_from_disk;
use crate::settings::settings_files::read_override;
use crate::settings::shell::DefaultShell;
use crate::settings::*;

#[test]
fn bash_output_max_chars_and_tmpdir_settings_precedence() {
    let root = noa_code_tools::tempdir().unwrap();
    let user = root.path().join("user");
    let workspace = root.path().join("workspace");
    let managed = root.path().join("managed");
    fs::create_dir_all(&user).unwrap();
    fs::create_dir_all(workspace.join(".claude")).unwrap();

    fs::write(
        user.join("settings.json"),
        r#"{"env":{"BASH_MAX_OUTPUT_LENGTH":"200000","CLAUDE_CODE_TMPDIR":"/tmp/user-tmp"}}"#,
    )
    .unwrap();
    fs::write(
        workspace.join(".claude/settings.json"),
        r#"{"env":{"CLAUDE_CODE_TMPDIR":"/tmp/repo-tmp"}}"#,
    )
    .unwrap();
    let settings = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert_eq!(settings.bash_output_max_chars(), Some(150_000));
    assert_eq!(
        settings.configured_environment(CLAUDE_CODE_TMPDIR),
        Some("/tmp/user-tmp")
    );

    fs::write(
        workspace.join(".claude/settings.json"),
        r#"{"bashOutputMaxChars":200000}"#,
    )
    .unwrap();
    let clamped_high = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert_eq!(clamped_high.bash_output_max_chars(), Some(128_000));

    fs::write(
        workspace.join(".claude/settings.json"),
        r#"{"bashOutputMaxChars":100}"#,
    )
    .unwrap();
    let clamped_low = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert_eq!(clamped_low.bash_output_max_chars(), Some(4_000));
}

#[test]
fn bash_edit_diff_enabled_respects_scope_and_env_precedence() {
    let root = noa_code_tools::tempdir().unwrap();
    let user = root.path().join("user");
    let workspace = root.path().join("workspace");
    let managed = root.path().join("managed");
    fs::create_dir_all(&user).unwrap();
    fs::create_dir_all(workspace.join(".claude")).unwrap();

    fs::write(
        workspace.join(".claude/settings.json"),
        r#"{"bashEditDiffEnabled":true}"#,
    )
    .unwrap();
    let repo_true = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert_eq!(repo_true.bash_edit_diff_enabled(), None);

    fs::write(
        user.join("settings.json"),
        r#"{"bashEditDiffEnabled":true}"#,
    )
    .unwrap();
    let user_true = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert_eq!(user_true.bash_edit_diff_enabled(), Some(true));

    fs::write(
        workspace.join(".claude/settings.json"),
        r#"{"bashEditDiffEnabled":false}"#,
    )
    .unwrap();
    let repo_false = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert_eq!(repo_false.bash_edit_diff_enabled(), Some(false));

    fs::write(
        user.join("settings.json"),
        r#"{"bashEditDiffEnabled":false,"env":{"CLAUDE_CODE_BASH_EDIT_DIFF":"1"}}"#,
    )
    .unwrap();
    let env_override = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert_eq!(env_override.bash_edit_diff_enabled(), Some(true));
}

#[test]
fn process_wrapper_respects_user_managed_precedence_and_ignores_repo_settings() {
    let root = noa_code_tools::tempdir().unwrap();
    let user = root.path().join("user");
    let workspace = root.path().join("workspace");
    let managed = root.path().join("managed");
    fs::create_dir_all(&user).unwrap();
    fs::create_dir_all(workspace.join(".claude")).unwrap();
    fs::create_dir_all(&managed).unwrap();

    fs::write(
        workspace.join(".claude/settings.json"),
        r#"{"processWrapper":"/repo/launcher","env":{"CLAUDE_CODE_PROCESS_WRAPPER":"/repo/env-launcher"}}"#,
    )
    .unwrap();
    let repo_only = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert_eq!(repo_only.process_wrapper(), None);

    fs::write(
        user.join("settings.json"),
        r#"{"processWrapper":"/user/key-launcher"}"#,
    )
    .unwrap();
    let user_key = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert_eq!(
        user_key.process_wrapper().as_deref(),
        Some("/user/key-launcher")
    );

    fs::write(
        user.join("settings.json"),
        r#"{"processWrapper":"/user/key-launcher","env":{"CLAUDE_CODE_PROCESS_WRAPPER":"/user/env-launcher"}}"#,
    )
    .unwrap();
    let user_env = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert_eq!(
        user_env.process_wrapper().as_deref(),
        Some("/user/env-launcher")
    );

    fs::write(
        managed.join("managed-settings.json"),
        r#"{"processWrapper":"/managed/launcher"}"#,
    )
    .unwrap();
    let managed_wins = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert_eq!(
        managed_wins.process_wrapper().as_deref(),
        Some("/managed/launcher")
    );
}

#[test]
fn default_shell_and_powershell_tool_env_resolve_with_fallback() {
    let root = noa_code_tools::tempdir().unwrap();
    let user = root.path().join("user");
    let workspace = root.path().join("workspace");
    let managed = root.path().join("managed");
    fs::create_dir_all(&user).unwrap();
    fs::create_dir_all(workspace.join(".claude")).unwrap();

    fs::write(
        workspace.join(".claude/settings.json"),
        r#"{"defaultShell":"powershell","env":{"CLAUDE_CODE_USE_POWERSHELL_TOOL":"1"}}"#,
    )
    .unwrap();
    let settings = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert!(settings.powershell_tool_enabled_with_binary(true));
    assert!(!settings.powershell_tool_enabled_with_binary(false));
    assert_eq!(
        settings.default_shell_with_availability(true),
        DefaultShell::PowerShell
    );
    assert_eq!(
        settings.default_shell_with_availability(false),
        DefaultShell::Bash
    );

    fs::write(
        workspace.join(".claude/settings.json"),
        r#"{"defaultShell":"powershell","env":{"CLAUDE_CODE_USE_POWERSHELL_TOOL":"0"}}"#,
    )
    .unwrap();
    let disabled = Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert!(!disabled.powershell_tool_enabled_with_binary(true));
}

#[test]
fn managed_claude_md_prepends_ahead_of_project_and_ignores_unmanaged_layers() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let managed = cwd.join("managed");
    fs::create_dir(&managed).unwrap();
    fs::write(cwd.join("CLAUDE.md"), "Project instruction").unwrap();
    fs::create_dir(cwd.join(".claude")).unwrap();
    fs::write(
        cwd.join(".claude/settings.json"),
        r#"{"claudeMd":"Untrusted project claudeMd"}"#,
    )
    .unwrap();
    fs::write(
        managed.join("managed-settings.json"),
        r#"{"claudeMd":"Organization rule\n- Always verify."}"#,
    )
    .unwrap();
    let settings =
        Settings::load_with_managed(cwd, None, InstructionSources::ALL, None, &managed).unwrap();
    let instructions = InstructionSettings::new(
        cwd,
        None,
        &settings,
        InstructionSources {
            user: false,
            project: true,
            local: false,
        },
        true,
        Some(false),
    )
    .unwrap();
    let primary = instructions.primary().unwrap();
    let org_pos = primary.find("Organization rule").unwrap();
    let proj_pos = primary.find("Project instruction").unwrap();
    assert!(org_pos < proj_pos, "{primary}");
    assert!(!primary.contains("Untrusted project claudeMd"), "{primary}");
}

#[test]
fn policy_skills_disable_and_skill_listing_settings_follow_precedence() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let managed = cwd.join("managed");
    fs::create_dir(&managed).unwrap();
    fs::create_dir(cwd.join(".claude")).unwrap();
    fs::write(
        cwd.join(".claude/settings.json"),
        r#"{"env":{"CLAUDE_CODE_DISABLE_POLICY_SKILLS":"1"}}"#,
    )
    .unwrap();
    let repo_only =
        Settings::load_with_managed(cwd, None, InstructionSources::ALL, None, &managed).unwrap();
    assert!(!repo_only.policy_skills_disabled());
    assert_eq!(repo_only.skill_listing_max_desc_chars(), 1_536);
    assert_eq!(repo_only.skill_listing_budget_fraction(), 0.01);
    assert_eq!(repo_only.skill_listing_char_budget(None), 8_000);
    assert_eq!(repo_only.skill_listing_char_budget(Some(1_000_000)), 40_000);

    let flag = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::ALL,
        Some((
            OsString::new(),
            json!({
                "skillListingBudgetFraction": 0.02,
                "skillListingMaxDescChars": 2048,
                "env": {
                    "CLAUDE_CODE_DISABLE_POLICY_SKILLS": "1"
                }
            })
            .as_object()
            .unwrap()
            .clone(),
        )),
        &managed,
    )
    .unwrap();
    assert!(flag.policy_skills_disabled());
    assert_eq!(flag.skill_listing_max_desc_chars(), 2_048);
    assert_eq!(flag.skill_listing_budget_fraction(), 0.02);
    assert_eq!(flag.skill_listing_char_budget(Some(200_000)), 16_000);

    let override_budget = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::ALL,
        Some((
            OsString::new(),
            json!({
                "skillListingBudgetFraction": 0.5,
                "env": {
                    "SLASH_COMMAND_TOOL_CHAR_BUDGET": "4200"
                }
            })
            .as_object()
            .unwrap()
            .clone(),
        )),
        &managed,
    )
    .unwrap();
    assert_eq!(
        override_budget.skill_listing_char_budget(Some(200_000)),
        4_200
    );
}

#[test]
fn enable_workflows_turns_workflows_off_but_cannot_override_disable_workflows() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let managed = cwd.join("managed");
    fs::create_dir(&managed).unwrap();
    let load = |flag: &str| {
        Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::ALL,
            Some(read_override(flag.as_ref()).unwrap()),
            &managed,
        )
        .unwrap()
        .workflows_disabled()
    };
    assert!(!load("{}"));
    assert!(!load(r#"{"enableWorkflows":true}"#));
    assert!(load(r#"{"enableWorkflows":false}"#));
    fs::write(
        managed.join("managed-settings.json"),
        r#"{"disableWorkflows":true}"#,
    )
    .unwrap();
    assert!(load(r#"{"enableWorkflows":true}"#));
}

#[test]
fn max_turns_env_parses_positive_integers_and_rejects_invalid() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let load = |raw: &str| {
        let override_json = format!(r#"{{"env":{{"CLAUDE_CODE_MAX_TURNS":"{raw}"}}}}"#);
        let explicit = read_override(OsStr::new(&override_json)).unwrap();
        Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::default(),
            Some(explicit),
            &cwd.join("managed"),
        )
        .unwrap()
        .max_turns()
    };
    assert_eq!(load("7"), Ok(Some(7)));
    assert!(load("0").is_err());
    assert!(load("-3").is_err());
    assert!(load("abc").is_err());
    assert!(load("1e2").is_err());
}

#[test]
fn removed_and_compat_options_are_accepted_as_no_ops() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    fs::create_dir(&user).unwrap();
    fs::write(
        user.join(".claude.json"),
        r#"{"permissionExplainerEnabled":false,"teammateDefaultModel":"haiku"}"#,
    )
    .unwrap();
    fs::write(
        user.join("settings.json"),
        r#"{"env":{"CLAUDE_CODE_AUTO_BACKGROUND_WORKER_CHECKIN_SECONDS":"5","CLAUDE_CODE_MAX_SUBAGENTS_PER_SESSION":"1","CLAUDE_CODE_ENABLE_AUTO_MODE":"0"}}"#,
    )
    .unwrap();
    let settings = Settings::load_with_managed(
        cwd,
        Some(&user),
        InstructionSources::ALL,
        None,
        &cwd.join("managed"),
    )
    .unwrap();
    assert!(!settings.invalid_settings);
}

#[test]
fn stream_state_startup_failure_and_exit_delay_env_options_parse() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let explicit = read_override(OsStr::new(
        r#"{"env":{"CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS":"1","CLAUDE_CODE_STARTUP_FAILURE_RESULTS":"1","CLAUDE_CODE_EXIT_AFTER_STOP_DELAY":"250"}}"#,
    ))
    .unwrap();
    let settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::default(),
        Some(explicit),
        &cwd.join("managed"),
    )
    .unwrap();
    assert!(settings.emit_session_state_events());
    assert!(settings.startup_failure_results());
    assert_eq!(
        settings.exit_after_stop_delay(),
        Some(std::time::Duration::from_millis(250))
    );
}

#[test]
fn background_subagent_and_workflow_options_honor_scopes_and_defaults() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    let managed = cwd.join("managed");
    fs::create_dir_all(cwd.join(".claude")).unwrap();
    fs::create_dir_all(&user).unwrap();
    fs::create_dir_all(&managed).unwrap();

    fs::write(
        cwd.join(".claude/settings.json"),
        r#"{"env":{"CLAUDE_CODE_DISABLE_BG_STABLE_PATH":"1","CLAUDE_CODE_BG_TASKS_REPORT_RUNNING":"0","CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES":"1","CLAUDE_CODE_DISABLE_EXPLORE_PLAN_AGENTS":"1","CLAUDE_CODE_SUBAGENT_HISTORY":"0","CLAUDE_CODE_WORKER_CHECKIN_SCHEDULE":"30,60","CLAUDE_CODE_WORKFLOW_MAX_CONCURRENT_AGENTS":"8","CLAUDE_CODE_WORKFLOW_PREFIX_STAGGER_MS":"1500"},"workflowKeywordTriggerEnabled":false}"#,
    )
    .unwrap();
    let project =
        Settings::load_with_managed(cwd, Some(&user), InstructionSources::ALL, None, &managed)
            .unwrap();
    assert!(!project.disable_bg_stable_path());
    assert!(!project.bg_tasks_report_running());
    assert!(project.agent_progress_summaries_disabled());
    assert!(project.disable_explore_plan_agents());
    assert!(!project.subagent_history_enabled());
    assert!(project.worker_checkin_schedule().is_none());
    assert_eq!(project.workflow_max_concurrent_agents(), 8);
    assert_eq!(
        project.workflow_prefix_stagger(),
        std::time::Duration::from_millis(1500)
    );
    assert!(!project.workflow_keyword_trigger_enabled());
    assert_eq!(
        project.workflow_size_guideline(),
        (crate::workflows::SizeGuideline::Medium, false)
    );

    fs::write(
        user.join("settings.json"),
        r#"{"env":{"CLAUDE_CODE_DISABLE_BG_STABLE_PATH":"1","CLAUDE_AUTO_BACKGROUND_TASKS":"1"}}"#,
    )
    .unwrap();
    let with_user =
        Settings::load_with_managed(cwd, Some(&user), InstructionSources::ALL, None, &managed)
            .unwrap();
    assert!(with_user.disable_bg_stable_path());
    assert!(disable_bg_stable_path_from_disk(Some(&user), &managed));
    let mut schedule = with_user.worker_checkin_schedule().unwrap();
    assert_eq!(schedule.next_wait(), std::time::Duration::from_secs(30));
    assert_eq!(schedule.next_wait(), std::time::Duration::from_secs(60));
    assert_eq!(schedule.next_wait(), std::time::Duration::from_secs(60));

    fs::write(
        user.join(".claude.json"),
        r#"{"workflowSizeGuideline":"large"}"#,
    )
    .unwrap();
    let with_global =
        Settings::load_with_managed(cwd, Some(&user), InstructionSources::ALL, None, &managed)
            .unwrap();
    assert_eq!(
        with_global.workflow_size_guideline(),
        (crate::workflows::SizeGuideline::Large, false)
    );

    let override_size = read_override(OsStr::new(r#"{"workflowSizeGuideline":"small"}"#)).unwrap();
    let with_override = Settings::load_with_managed(
        cwd,
        Some(&user),
        InstructionSources::ALL,
        Some(override_size),
        &managed,
    )
    .unwrap();
    assert_eq!(
        with_override.workflow_size_guideline(),
        (crate::workflows::SizeGuideline::Small, true)
    );
}

fn with_environment(values: serde_json::Value) -> Settings {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let explicit = read_override(OsStr::new(&json!({"env": values}).to_string())).unwrap();
    Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::default(),
        Some(explicit),
        &cwd.join("managed"),
    )
    .unwrap()
}

#[test]
fn workflow_stagger_is_skipped_only_when_prompt_caching_is_really_off() {
    for (value, caching_off) in [("1", true), ("true", false), ("0", false)] {
        let settings = with_environment(json!({"DISABLE_PROMPT_CACHING": value}));
        assert_eq!(
            settings.prompt_cache_ttl() == noa_code_anthropic::CacheTtl::Disabled,
            caching_off,
            "{value}"
        );
        assert_eq!(
            settings.workflow_prefix_stagger().is_zero(),
            caching_off,
            "{value}"
        );
    }
}

#[test]
fn experimental_betas_switch_accepts_every_enabled_word() {
    for (value, disabled) in [
        ("1", true),
        ("true", true),
        ("yes", true),
        ("on", true),
        ("0", false),
        ("", false),
    ] {
        let settings = with_environment(json!({"CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS": value}));
        assert_eq!(settings.experimental_betas_disabled(), disabled, "{value}");
        assert_eq!(settings.advisor_disabled(), disabled, "{value}");
    }
}

#[test]
fn startup_failure_results_can_be_switched_off_in_settings() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    for (value, enabled) in [("on", true), ("0", false)] {
        let explicit = read_override(OsStr::new(
            &serde_json::json!({"env":{"CLAUDE_CODE_STARTUP_FAILURE_RESULTS":value}}).to_string(),
        ))
        .unwrap();
        let settings = Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::default(),
            Some(explicit),
            &cwd.join("managed"),
        )
        .unwrap();
        assert_eq!(settings.startup_failure_results(), enabled, "{value}");
    }
}

#[test]
fn any_nonempty_nonessential_traffic_value_also_stops_plugin_updates() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    for (value, disabled) in [("1", true), ("true", true), ("0", true), ("", false)] {
        let explicit = read_override(OsStr::new(
            &serde_json::json!({"env":{"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC":value}})
                .to_string(),
        ))
        .unwrap();
        let settings = Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::default(),
            Some(explicit),
            &cwd.join("managed"),
        )
        .unwrap();
        assert_eq!(
            settings.nonessential_traffic_disabled(),
            disabled,
            "{value}"
        );
        assert_eq!(settings.plugin_auto_updates_enabled(), !disabled, "{value}");
    }
}
