use std::collections::BTreeSet;

use noa_code_agent::InstructionSources;
use noa_code_tools::FilePermissions;
use serde_json::json;

use crate::sdk_hooks::CONFIG_CHANGE;
use crate::settings::Settings;

use super::*;

#[tokio::test]
async fn dialog_expiry_uses_personal_flag_and_managed_presets_in_order() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path();
    let user = cwd.join("config");
    let project = cwd.join(".claude");
    let managed = cwd.join("policy");
    for dir in [&user, &project, &managed] {
        std::fs::create_dir(dir).unwrap();
    }
    for file in ["settings.json", "settings.local.json"] {
        std::fs::write(project.join(file), r#"{"dialogExpiry":"never"}"#).unwrap();
    }
    let load = |flags: Option<&str>| {
        Settings::load_with_managed(
            cwd,
            Some(&user),
            InstructionSources::ALL,
            flags.map(|flags| (flags.into(), object(flags.as_bytes()).unwrap())),
            &managed,
        )
        .unwrap()
    };
    let settings = load(None);
    assert_eq!(
        settings.dialog_expiry(),
        (TimeoutPreset::FiveMinutes, false)
    );
    settings
        .save_dialog_expiry(&user, TimeoutPreset::Never)
        .unwrap();
    assert_eq!(settings.dialog_expiry(), (TimeoutPreset::Never, false));
    assert_eq!(load(None).dialog_expiry(), (TimeoutPreset::Never, false));

    let flags = Some(r#"{"dialogExpiry":"10m"}"#);
    assert_eq!(
        load(flags).dialog_expiry(),
        (TimeoutPreset::TenMinutes, true)
    );
    let policy = managed.join("managed-settings.json");
    std::fs::write(&policy, r#"{"dialogExpiry":"60s"}"#).unwrap();
    let settings = load(flags);
    assert_eq!(settings.dialog_expiry(), (TimeoutPreset::Minute, true));

    let _watch = settings.watch_config_changes(cwd, Some(&user), InstructionSources::ALL, None);
    std::fs::write(&policy, r#"{"dialogExpiry":"5m"}"#).unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while settings.dialog_expiry() != (TimeoutPreset::FiveMinutes, true) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn managed_permission_policy_filters_sources_and_preserves_session_restrictions() {
    use noa_code_tools::{ClaudePermissionMode, PermissionUpdate, WebTool};

    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path();
    let project = cwd.join(".claude");
    let user = cwd.join("config");
    let managed_dir = cwd.join("policy");
    for directory in [&project, &user, &managed_dir] {
        std::fs::create_dir(directory).unwrap();
    }
    let user_file = user.join("settings.json");
    let original = json!({"permissions":{"allow":["Bash(fixture-user)"],
        "deny":["Read(./user.txt)", "NotebookEdit"],"defaultMode":"acceptEdits"}});
    std::fs::write(&user_file, original.to_string()).unwrap();
    let project_file = project.join("settings.json");
    std::fs::write(
        &project_file,
        json!({"permissions":{"deny":["Read(./project.txt)"]}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        project.join("settings.local.json"),
        json!({"permissions":{"deny":["Read(./local.txt)"]}}).to_string(),
    )
    .unwrap();
    let flag = json!({"allowManagedPermissionRulesOnly":true,
        "permissions":{"allow":["Bash(fixture-flag)"], "deny":["Read(./flag.txt)"]}});
    let policy_file = managed_dir.join("managed-settings.json");
    let policy = |locked| {
        json!({"allowManagedPermissionRulesOnly":locked,
        "permissions":{"allow":["Bash","Bash(fixture-managed)"], "deny":["Read(./managed.txt)"]}})
    };
    std::fs::write(&policy_file, policy(false).to_string()).unwrap();
    let load = || {
        let mut settings = Settings::load_with_managed(
            cwd,
            Some(&user),
            InstructionSources::ALL,
            Some((flag.to_string().into(), flag.as_object().unwrap().clone())),
            &managed_dir,
        )
        .unwrap();
        Arc::get_mut(&mut settings.permissions)
            .unwrap()
            .add_settings(
                cwd,
                cwd,
                false,
                json!({"permissions":{
                    "deny":["WebFetch(domain:cli-policy.invalid)"]
                }})
                .as_object()
                .unwrap(),
            )
            .unwrap();
        settings
            .configure_permissions(cwd, None, None, None, &["Bash(fixture-cli)".into()])
            .unwrap();
        settings
    };
    let settings = load();
    let rules = &settings.permissions;
    let (tools, _) = noa_code_tools::session_tools_with_file_feedback(
        noa_code_tools::PermissionMode::WorkspaceWrite,
        |_| false,
        noa_code_tools::ProtectedPaths::default(),
        rules.clone(),
        None,
        None,
    );
    let notebook_available =
        || crate::context_view::available_specs(&tools).any(|spec| spec.name == "NotebookEdit");
    assert!(!notebook_available());
    let live_flags = FilePermissions::compile(
        cwd,
        cwd,
        false,
        json!({"permissions":{"allow":["Bash(fixture-sdk)"],"deny":["Read(./sdk.txt)"]}})
            .as_object()
            .unwrap(),
        &Map::new(),
    )
    .unwrap();
    rules.replace_flag_permissions(live_flags.clone());
    let session_updates = |allow, deny| {
        json!([
            {"type":"addRules","destination":"session","behavior":"allow",
                "rules":[{"toolName":"Bash", "ruleContent":allow}]},
            {"type":"addRules","destination":"session","behavior":"deny",
                "rules":[{"toolName":"Read","ruleContent":deny}]},
            {"type":"addRules","destination":"session","behavior":"ask",
                "rules":[{"toolName":"Bash"}]}
        ])
    };
    rules
        .apply_session_updates(
            cwd,
            &session_updates("fixture-session", "./session.txt"),
            |_, _| Ok(true),
        )
        .unwrap();
    let allows = || {
        rules
            .shell_allow_patterns()
            .into_iter()
            .collect::<BTreeSet<_>>()
    };
    let expected = [
        "fixture-cli",
        "fixture-flag",
        "fixture-managed",
        "fixture-sdk",
        "fixture-session",
        "fixture-user",
    ]
    .map(str::to_owned)
    .into_iter()
    .collect::<BTreeSet<_>>();
    assert_eq!(allows(), expected);
    assert_eq!(
        rules.configured_mode(),
        Some(ClaudePermissionMode::AcceptEdits)
    );
    assert!(rules.shell_approval_required());
    let cli_denied =
        || !rules.permits_web_replacement(WebTool::Fetch, Some("cli-policy.invalid"), false);
    assert!(cli_denied());
    let permits = |name| rules.permits_context_file(&cwd.join(name));
    for name in [
        "flag.txt",
        "local.txt",
        "managed.txt",
        "project.txt",
        "sdk.txt",
        "session.txt",
        "user.txt",
    ] {
        assert!(!permits(name), "{name}");
    }

    let _watch = settings
        .watch_config_changes(cwd, Some(&user), InstructionSources::ALL, None)
        .unwrap();
    let wait_for_policy = async |locked| {
        tokio::time::timeout(Duration::from_secs(4), async {
            while rules.only_managed_permission_rules() != locked {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    };
    std::fs::write(&policy_file, policy(true).to_string()).unwrap();
    wait_for_policy(true).await;
    assert!(notebook_available());
    let locked_launch = load();
    assert_eq!(
        locked_launch.permissions.shell_allow_patterns(),
        ["fixture-managed"]
    );
    assert!(!locked_launch.permissions.shell_approval_required());
    assert_eq!(allows(), BTreeSet::from(["fixture-managed".into()]));
    for name in [
        "flag.txt",
        "local.txt",
        "project.txt",
        "sdk.txt",
        "user.txt",
    ] {
        assert!(permits(name), "{name}");
    }
    for name in ["managed.txt", "session.txt"] {
        assert!(!permits(name), "{name}");
    }
    assert!(cli_denied());
    assert!(rules.shell_approval_required());
    assert_eq!(
        rules.configured_mode(),
        Some(ClaudePermissionMode::AcceptEdits)
    );
    assert_eq!(
        rules
            .preview_flag_permissions(&live_flags)
            .shell_allow_patterns(),
        ["fixture-managed"]
    );
    rules
        .apply_session_updates(
            cwd,
            &session_updates("fixture-discarded", "./session-new.txt"),
            |_, _| Ok(true),
        )
        .unwrap();
    assert!(!permits("session-new.txt"));

    let saved = PermissionUpdate::parse(&json!([
        {"type":"addRules","destination":"userSettings","behavior":"deny",
            "rules":[{"toolName":"Read","ruleContent":"./discarded.txt"}]},
    ]))
    .unwrap();
    settings
        .permission_files
        .apply(rules, cwd, saved[0].destination, &[&saved[0].operation])
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&user_file).unwrap(),
        original.to_string()
    );
    rules.replace_flag_permissions(FilePermissions::default());
    assert_eq!(allows(), BTreeSet::from(["fixture-managed".into()]));
    std::fs::write(
        &policy_file,
        json!({
            "allowManagedPermissionRulesOnly":false,
            "permissions":{"deny":["Cd(!fixture)"]},
            "outputStyle":"policy fixture"
        })
        .to_string(),
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while settings.config_files().output_style().flatten().as_deref() != Some("policy fixture")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(rules.only_managed_permission_rules());
    assert!(!permits("managed.txt"));
    assert!(permits("user.txt"));

    std::fs::write(&policy_file, policy(true).to_string()).unwrap();
    let fragments = managed_dir.join("managed-settings.d");
    std::fs::create_dir(&fragments).unwrap();
    std::fs::write(
        fragments.join("99-policy.json"),
        json!({
            "allowManagedPermissionRulesOnly":false,
            "permissions":{"deny":["Read(./managed-extra.txt)"]}
        })
        .to_string(),
    )
    .unwrap();
    wait_for_policy(false).await;
    assert!(!notebook_available());
    let mut expected = expected;
    expected.remove("fixture-sdk");
    assert_eq!(allows(), expected);
    assert!(!permits("project.txt"));
    assert!(!permits("session-new.txt"));
    assert!(permits("discarded.txt"));
    assert!(permits("sdk.txt"));
    assert!(!permits("managed-extra.txt"));
    assert!(
        settings
            .permission_files
            .managed_summary()
            .iter()
            .any(|rule| { rule == "managed settings · deny · Read(./managed-extra.txt)" })
    );
}

#[tokio::test]
async fn command_config_change_blocks_live_settings_but_cannot_block_managed_settings() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path();
    let project = cwd.join(".claude");
    let managed = cwd.join("policy");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(&managed).unwrap();
    let file = project.join("settings.json");
    let policy = managed.join("managed-settings.json");
    let candidate = cwd.join("candidate.txt");
    let project_change = |host: &str, deny: bool| {
        let rules = if deny {
            json!(["Read(./candidate.txt)"])
        } else {
            json!([])
        };
        json!({"env":{"ANTHROPIC_BASE_URL":host},"permissions":{"deny":rules}})
    };
    std::fs::write(
        &file,
        project_change("https://original.invalid", true).to_string(),
    )
    .unwrap();
    let config = json!({"hooks":{"ConfigChange":[
        {"matcher":"project_settings","hooks":[{"type":"command","command":
            "cat >> project-changes.jsonl; [ -f approve-change ] || exit 2"
        }]},
        {"matcher":"policy_settings","hooks":[{"type":"command","command":
            "cat >> policy-changes.jsonl; exit 2"
        }]}
    ]}});
    let mut settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::ALL,
        Some((
            config.to_string().into(),
            config.as_object().unwrap().clone(),
        )),
        &managed,
    )
    .unwrap();
    settings.trusted_workspace_gateway = true;
    settings
        .directories
        .start_session(None, Some("fixture-session"), false, true)
        .unwrap();
    let watch = settings
        .watch_config_changes(cwd, None, InstructionSources::ALL, None)
        .unwrap();
    let snapshot = settings.gateway_settings_source().unwrap();
    let is_host = |host: &str| snapshot().unwrap().value("ANTHROPIC_BASE_URL") == Some(host);
    let wait = async |condition: &dyn Fn() -> bool| {
        tokio::time::timeout(Duration::from_secs(4), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    };
    assert!(is_host("https://original.invalid"));
    assert!(!settings.permissions.permits_context_file(&candidate));
    std::fs::write(
        &file,
        project_change("https://blocked.invalid", false).to_string(),
    )
    .unwrap();
    wait(&|| settings.directories.config_files.0.lock().unwrap().entries[&file].blocked).await;
    assert!(is_host("https://original.invalid"));
    assert!(!settings.permissions.permits_context_file(&candidate));

    std::fs::write(cwd.join("approve-change"), "").unwrap();
    std::fs::write(
        &file,
        project_change("https://approved.invalid", false).to_string(),
    )
    .unwrap();
    wait(&|| is_host("https://approved.invalid")).await;
    assert!(settings.permissions.permits_context_file(&candidate));
    let project_events = std::fs::read_to_string(cwd.join("project-changes.jsonl")).unwrap();
    assert_eq!(project_events.lines().count(), 2);

    std::fs::write(
        &policy,
        json!({
            "env":{"ANTHROPIC_BASE_URL":"https://managed.invalid"},
            "hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"pwd"}]}]}
        })
        .to_string(),
    )
    .unwrap();
    let policy_event = cwd.join("policy-changes.jsonl");
    wait(&|| {
        std::fs::read(&policy_event)
            .ok()
            .is_some_and(|bytes| serde_json::from_slice::<Value>(&bytes).is_ok())
    })
    .await;
    assert!(is_host("https://managed.invalid"));
    let event: Value = serde_json::from_slice(&std::fs::read(policy_event).unwrap()).unwrap();
    assert_eq!(event["source"], POLICY);
    assert_eq!(event["file_path"], json!(policy));
    assert_eq!(event["session_id"], "fixture-session");
    assert!(event.get("permission_mode").is_none());
    wait(&|| settings.directories.has_prompt_hooks()).await;
    std::fs::remove_file(&policy).unwrap();
    wait(&|| !settings.directories.has_prompt_hooks()).await;
    drop(watch);
}

#[tokio::test]
async fn saving_a_model_does_not_activate_an_unapproved_user_hook() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path();
    let user = cwd.join("config");
    let project = cwd.join(".claude");
    std::fs::create_dir(&user).unwrap();
    std::fs::create_dir(&project).unwrap();
    let user_file = user.join("settings.json");
    std::fs::write(&user_file, "{}").unwrap();
    let flag = json!({"hooks":{"ConfigChange":[{"matcher":"user_settings","hooks":[
        {"type":"command","command":"exit 2"}
    ]}]}});
    let settings = Settings::load_with_managed(
        cwd,
        Some(&user),
        InstructionSources::ALL,
        Some((flag.to_string().into(), flag.as_object().unwrap().clone())),
        &cwd.join("policy"),
    )
    .unwrap();
    settings
        .directories
        .start_session(None, Some("fixture"), false, true)
        .unwrap();
    std::fs::write(
        &user_file,
        json!({"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"pwd"}]}]}})
            .to_string(),
    )
    .unwrap();
    let _watch = settings
        .watch_config_changes(cwd, Some(&user), InstructionSources::ALL, None)
        .unwrap();
    let wait = async |condition: &dyn Fn() -> bool| {
        tokio::time::timeout(Duration::from_secs(4), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    };
    let files = &settings.directories.config_files;
    wait(&|| files.0.lock().unwrap().entries[&user_file].blocked).await;
    Settings::save_model_choice(&settings.directories, &user, Some("sonnet"), None).unwrap();
    let applied = files.applied(&user_file).unwrap().unwrap();
    assert_eq!(applied["model"], "sonnet");
    assert!(!applied.contains_key("hooks"));

    std::fs::write(
        project.join("settings.json"),
        json!({
            "disableSkillShellExecution":true,
            "hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"date"}]}]}
        })
        .to_string(),
    )
    .unwrap();
    wait(&|| settings.directories.skill_shell_disabled()).await;
    assert!(!settings.directories.has_prompt_hooks());
    assert!(settings.directories.has_turn_hooks(CONFIG_CHANGE));
}
