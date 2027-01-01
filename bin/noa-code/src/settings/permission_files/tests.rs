use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;

use super::*;

#[test]
fn doctor_auto_default_preserves_concurrent_edits_and_checks_the_reviewed_value() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let user = cwd.join("user");
    let path = user.join("settings.json");
    let files = PermissionFiles::new(&cwd, Some(&user), InstructionSources::ALL, None);
    assert!(files.user_default_mode(&path).unwrap().is_none());
    fs::create_dir(&user).unwrap();
    let mut layer = json!({"permissions":{"defaultMode":"acceptEdits","deny":["Bash(rm *)"]}});
    fs::write(&path, layer.to_string()).unwrap();
    assert!(
        files
            .save_user_default_mode(&path, ClaudePermissionMode::Auto, None)
            .is_err()
    );
    let reviewed = files.user_default_mode(&path).unwrap();
    layer["permissions"]["defaultMode"] = json!("default");
    fs::write(&path, layer.to_string()).unwrap();
    assert!(
        files
            .save_user_default_mode(&path, ClaudePermissionMode::Auto, reviewed.as_ref())
            .is_err()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), layer.to_string());
    let reviewed = files.user_default_mode(&path).unwrap();
    layer["permissions"]["ask"] = json!(["Bash"]);
    layer["autoMemoryEnabled"] = json!(false);
    fs::write(&path, layer.to_string()).unwrap();
    files
        .save_user_default_mode(&path, ClaudePermissionMode::Auto, reviewed.as_ref())
        .unwrap();
    layer["permissions"]["defaultMode"] = json!("auto");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap(),
        layer
    );
}

#[test]
fn doctor_auto_default_refuses_a_retargeted_personal_settings_directory() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let user = cwd.join("user");
    let original = cwd.join("original");
    let replacement = cwd.join("replacement");
    fs::create_dir(&original).unwrap();
    fs::create_dir(&replacement).unwrap();
    std::os::unix::fs::symlink(&original, &user).unwrap();
    let files = PermissionFiles::new(&cwd, Some(&user), InstructionSources::ALL, None);
    let reviewed = files.user_path().unwrap();
    assert_eq!(reviewed, original.join("settings.json"));
    assert!(files.user_default_mode(&reviewed).unwrap().is_none());
    fs::remove_file(&user).unwrap();
    std::os::unix::fs::symlink(&replacement, &user).unwrap();
    assert!(
        files
            .save_user_default_mode(&reviewed, ClaudePermissionMode::Auto, None)
            .is_err()
    );
    assert!(!reviewed.exists());
    assert!(!replacement.join("settings.json").exists());
}

#[test]
fn auto_mode_cleanup_reloads_personal_allows_and_preserves_new_edits() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    fs::create_dir(&user).unwrap();
    let file = user.join("settings.json");
    let original = r#"{"permissions":{"allow":["Bash (*)","Bash(git reset --hard fixture)","Bash(git status)"],"ask":["Write"]},"theme":"dark"}"#;
    fs::write(&file, original).unwrap();
    let settings = crate::settings::Settings::load_with_managed(
        cwd,
        Some(&user),
        InstructionSources::ALL,
        None,
        &cwd.join("managed"),
    )
    .unwrap();
    let files = &settings.permission_files;
    let rules = &settings.permissions;
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    assert!(!rules.shell_approval_required());
    let reviewed = files.user_allow_rules().unwrap();
    let selected = [json!("Bash (*)"), json!("Bash(git reset --hard fixture)")];
    let newer = original.replace("Bash(git status)", "Bash(git diff)");
    fs::write(&file, &newer).unwrap();
    assert!(
        files
            .remove_reviewed_user_allow_rules(rules, &reviewed, &selected)
            .is_err()
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), newer);
    assert!(!rules.shell_approval_required());
    let reviewed = files.user_allow_rules().unwrap();
    files
        .remove_reviewed_user_allow_rules(rules, &reviewed, &selected)
        .unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"permissions":{"allow":["Bash(git diff)"],"ask":["Write"]},"theme":"dark"})
    );
    assert!(rules.shell_approval_required());
    assert_eq!(rules.shell_allow_patterns(), ["git diff"]);
    let (prefix, lines) = files.updated_user_allow_summary().unwrap();
    assert_eq!(lines, [format!("{prefix}Bash(git diff)")]);
}

#[test]
fn removing_a_workspace_rule_revokes_only_its_exact_approval() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let project = cwd.join(".claude");
    fs::create_dir(&project).unwrap();
    let path = project.join("settings.json");
    let initial = json!({"permissions":{"allow":["Bash(*)", "Bash(git status)"],"deny":["Edit"]}});
    fs::write(&path, initial.to_string()).unwrap();
    let state = cwd.join("private-state");
    let files = PermissionFiles::new(&cwd, None, InstructionSources::ALL, None)
        .with_test_state(state.clone());
    DirBuilder::new().mode(0o700).create(&state).unwrap();
    let ledger = SettingsFile::open(&state, APPROVAL_FILE, false).unwrap();
    let approvals = json!({"allow":["Bash(*)", "Bash(git status)"]});
    ledger
        .save(
            json!({(path.display().to_string()): approvals})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    drop(ledger);

    let rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    let active = FilePermissions::compile(
        &cwd,
        &cwd,
        true,
        initial.as_object().unwrap(),
        approvals.as_object().unwrap(),
    )
    .unwrap();
    rules.replace_file_permissions(path.clone(), active);
    assert!(!rules.shell_approval_required());
    files
        .remove_rule(&rules, &path, RuleBehavior::Allow, "Bash(*)")
        .unwrap();
    assert!(rules.shell_approval_required());
    assert_eq!(rules.shell_allow_patterns(), ["git status"]);
    let current = read_object(&path, &project).unwrap();
    assert_eq!(
        current["permissions"],
        json!({"allow":["Bash(git status)"],"deny":["Edit"]})
    );
    assert_eq!(
        files.approvals(&path, &current, None).unwrap()["allow"],
        json!(["Bash(git status)"])
    );
}

#[test]
fn replacing_a_file_policy_preserves_other_settings_and_other_sources() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let config = cwd.join(".claude");
    fs::create_dir(&config).unwrap();
    let user_dir = cwd.join("user");
    fs::create_dir(&user_dir).unwrap();
    let project = config.join("settings.json");
    let user = user_dir.join("settings.json");
    let project_layer = json!({"theme":"dark","permissions":{"deny":["Read(./project.txt)"]}});
    let user_layer = json!({"permissions":{"deny":["Read(./user.txt)"]}});
    fs::write(&project, project_layer.to_string()).unwrap();
    fs::write(&user, user_layer.to_string()).unwrap();

    let mut settings = PermissionFiles::new(&cwd, Some(&user_dir), InstructionSources::ALL, None);
    settings.state = Some(cwd.join("private-state"));
    let rules = PermissionRules::default();
    for (path, source, workspace, layer) in [
        (&project, &cwd, true, project_layer),
        (&user, &user_dir, false, user_layer),
    ] {
        let active = FilePermissions::compile(
            &cwd,
            source,
            workspace,
            layer.as_object().unwrap(),
            &Map::new(),
        )
        .unwrap();
        rules.replace_file_permissions(path.clone(), active);
    }
    assert!(!rules.permits_context_file(&cwd.join("project.txt")));
    assert!(!rules.permits_context_file(&cwd.join("user.txt")));
    let entries = PermissionUpdate::parse(&json!([
        {"type":"replaceRules","destination":"projectSettings","behavior":"deny",
         "rules":[{"toolName":"Read","ruleContent":"./replacement.txt"}]}
    ]))
    .unwrap();
    settings
        .apply(
            &rules,
            &cwd,
            entries[0].destination,
            &[&entries[0].operation],
        )
        .unwrap();
    assert!(rules.permits_context_file(&cwd.join("project.txt")));
    assert!(!rules.permits_context_file(&cwd.join("replacement.txt")));
    assert!(!rules.permits_context_file(&cwd.join("user.txt")));

    let saved: Value = serde_json::from_slice(&fs::read(&project).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"theme":"dark","permissions":{"deny":["Read(./replacement.txt)"]}})
    );
}

#[tokio::test]
async fn saving_a_rule_uses_the_approved_settings_after_a_rejected_reload() {
    use crate::settings::{LaunchMode, Settings, managed::PluginPolicy};

    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path().canonicalize().unwrap();
    let project = cwd.join(".claude");
    fs::create_dir(&project).unwrap();
    let path = project.join("settings.json");
    let first = cwd.join("first");
    let rejected = cwd.join("rejected");
    for dir in [&first, &rejected] {
        fs::create_dir(dir).unwrap();
    }
    let config = |rule: &str, directory: &Path| {
        json!({"permissions":{"allow":[format!("Bash({rule})")],"additionalDirectories":[directory]}})
            .to_string()
    };
    fs::write(&path, config("printf first", &first)).unwrap();
    let gate = json!({"hooks":{"ConfigChange":[{"matcher":"project_settings","hooks":[
        {"type":"command","command":"touch reviewed; [ -f allow-reload ] || exit 2"}
    ]}]}});
    let mut settings = Settings::load_for_launch(
        &cwd,
        None,
        InstructionSources::ALL,
        Some((gate.to_string().into(), gate.as_object().unwrap().clone())),
        PluginPolicy::default(),
        LaunchMode {
            workspace_permissions_approved: true,
            ..LaunchMode::default()
        },
    )
    .unwrap();
    settings.permission_files.state = Some(cwd.join("private"));
    settings
        .directories
        .start_session(None, Some("fixture"), false, true)
        .unwrap();
    let _watch = settings
        .watch_config_changes(&cwd, None, InstructionSources::ALL, None)
        .unwrap();
    assert_eq!(
        settings.permissions.shell_allow_patterns(),
        ["printf first"]
    );
    assert_eq!(
        settings.permissions.additional_directories(),
        std::slice::from_ref(&first)
    );
    fs::write(&path, config("printf rejected", &rejected)).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        while !cwd.join("reviewed").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let entries = PermissionUpdate::parse(&json!([
        {"type":"addRules","destination":"projectSettings","behavior":"allow",
         "rules":[{"toolName":"Bash","ruleContent":"printf saved"}]}
    ]))
    .unwrap();
    settings
        .permission_files
        .apply(
            &settings.permissions,
            &cwd,
            entries[0].destination,
            &[&entries[0].operation],
        )
        .unwrap();
    assert_eq!(
        settings.permissions.shell_allow_patterns(),
        ["printf first", "printf saved"]
    );
    assert_eq!(settings.permissions.additional_directories(), [first]);
    let disk = fs::read_to_string(&path).unwrap();
    assert!(disk.contains("Bash(printf rejected)"));
    assert!(disk.contains("Bash(printf saved)"));

    fs::write(cwd.join("allow-reload"), "").unwrap();
    fs::write(&path, config("printf accepted", &rejected)).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        while settings.permissions.additional_directories() != [rejected.clone()] {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        settings.permissions.shell_allow_patterns(),
        ["printf accepted"]
    );
}
