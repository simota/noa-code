use super::*;

#[test]
fn end_conversation_rules_are_kept_when_settings_are_combined() {
    use super::{FilePermissions, Map, PermissionRules, json};

    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path();
    let value = json!({"permissions":{"deny":["EndConversation"],"allow":["EndConversation"]}});
    let active =
        FilePermissions::compile(cwd, cwd, false, value.as_object().unwrap(), &Map::new()).unwrap();
    let rules = PermissionRules::default();
    rules.replace_file_permissions(cwd.join("user.json"), active);
    assert!(!rules.permits_tool("EndConversation"));
    assert!(rules.explicitly_allows_end_conversation());
}

#[test]
fn loading_replaceable_permission_files_keeps_saved_subagent_policy_compatible() {
    use super::{FilePermissions, Map, PermissionMode, PermissionRules, json};

    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let mut legacy = PermissionRules::default();
    let mut layered = PermissionRules::default();
    let settings = [
        (
            "user",
            false,
            json!({
                "permissions":{"allow":["Bash(printf ok)"],"ask":["Read(./confirm.txt)"]},
                "sandbox":{"filesystem":{"denyRead":["./private.txt"]}}
            }),
        ),
        (
            "repo",
            true,
            json!({"permissions":{"deny":["Write(./project.txt)"]}}),
        ),
    ];
    for (source, repo, value) in settings {
        let object = value.as_object().unwrap();
        legacy.add_settings(&cwd, &cwd, repo, object).unwrap();
        let active = FilePermissions::compile(&cwd, &cwd, repo, object, &Map::new()).unwrap();
        layered.replace_file_permissions(cwd.join(source), active);
    }
    legacy
        .add_allow_rules(&cwd, &cwd, ["Write(./approved.txt)"])
        .unwrap();
    layered
        .add_cli_allow_rules(&cwd, ["Write(./approved.txt)"])
        .unwrap();
    let protected = crate::ProtectedPaths::default();
    let old = legacy.subagent_policy(PermissionMode::WorkspaceWrite, &protected);
    assert_eq!(
        layered.subagent_policy(PermissionMode::WorkspaceWrite, &protected),
        old
    );

    let empty = FilePermissions::compile(&cwd, &cwd, false, &Map::new(), &Map::new()).unwrap();
    layered.update_file_permissions(cwd.join("user"), empty);
    assert!(!layered.permits_context_file(&cwd.join("private.txt")));
    assert_ne!(
        layered.subagent_policy(PermissionMode::WorkspaceWrite, &protected),
        old
    );
}

#[tokio::test]
async fn split_teammates_keep_shell_and_mcp_settings_but_ask_for_cli_grants() {
    use super::{Access, ClaudePermissionMode, FilePermissions, Map, PermissionRules, json};

    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let settings = json!({"permissions":{
        "allow":["Bash(printf configured)","mcp__fixtures__configured"],
        "deny":["Bash(printf blocked)","mcp__fixtures__blocked"]
    }});
    let settings = FilePermissions::compile(
        &cwd,
        &cwd,
        false,
        settings.as_object().unwrap(),
        &Map::new(),
    )
    .unwrap();
    let mut rules = PermissionRules::default();
    rules.replace_flag_permissions(settings);
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    rules
        .add_cli_allow_rules(
            &cwd,
            [
                "Bash(printf cli)",
                "Bash(printf blocked)",
                "mcp__fixtures__read",
                "mcp__fixtures__blocked",
            ],
        )
        .unwrap();
    let tool_rules = rules.clone();
    let bash = |command| tool_rules.shell_command_access("Bash", command);
    let lead_grants = || {
        assert!(matches!(bash("printf cli"), Access::Allow));
        assert!(matches!(
            tool_rules.mcp_rule("mcp__fixtures__read"),
            Some(Access::Allow)
        ));
        assert!(matches!(bash("printf blocked"), Access::Deny));
    };
    lead_grants();
    rules
        .with_teammate_mode(|mode| mode, async { lead_grants() })
        .await;
    rules
        .with_teammate_permissions(true, |mode| mode, async {
            assert!(matches!(bash("printf cli"), Access::Ask));
            assert!(tool_rules.mcp_rule("mcp__fixtures__read").is_none());
            assert!(matches!(bash("printf configured"), Access::Allow));
            assert!(matches!(
                tool_rules.mcp_rule("mcp__fixtures__configured"),
                Some(Access::Allow)
            ));
            assert!(matches!(
                tool_rules.mcp_rule("mcp__fixtures__blocked"),
                Some(Access::Deny)
            ));
            assert!(matches!(bash("printf blocked"), Access::Deny));
        })
        .await;
    lead_grants();
}

#[tokio::test]
async fn split_teammates_keep_file_settings_but_ask_for_cli_grants() {
    use super::{Access, FilePermissions, Map, PermissionRules, json};

    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let settings = json!({"permissions":{
        "allow":["Write(./configured.txt)"],
        "deny":["Write(./blocked.txt)"]
    }});
    let settings = FilePermissions::compile(
        &cwd,
        &cwd,
        false,
        settings.as_object().unwrap(),
        &Map::new(),
    )
    .unwrap();
    let mut rules = PermissionRules::default();
    rules.replace_flag_permissions(settings);
    rules
        .add_cli_allow_rules(&cwd, ["Write(./cli.txt)", "Write(./blocked.txt)"])
        .unwrap();
    let tool_rules = rules.clone();
    let file = |name: &str| {
        let path = cwd.join(name);
        tool_rules.file_change_rule(&path, &path, true)
    };
    assert!(matches!(file("cli.txt"), (Access::Allow, true)));
    rules
        .with_teammate_permissions(true, |mode| mode, async {
            assert!(matches!(file("cli.txt"), (Access::Allow, false)));
            assert!(matches!(file("configured.txt"), (Access::Allow, true)));
            assert!(matches!(file("blocked.txt"), (Access::Deny, false)));
        })
        .await;
    assert!(matches!(file("cli.txt"), (Access::Allow, true)));
}

#[test]
fn session_updates_replace_only_session_grants_and_publish_atomically() {
    use super::{Access, ClaudePermissionMode, PermissionRules, json};

    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let root = cwd.join("root");
    let launch_root = cwd.join("launch");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&launch_root).unwrap();
    let mut rules = PermissionRules::default();
    let settings = json!({"permissions":{"deny":["Write(./blocked)"]}});
    rules
        .add_settings(&cwd, &cwd, false, settings.as_object().unwrap())
        .unwrap();
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    rules.add_directory(&cwd, &launch_root).unwrap();
    let other = rules.clone();
    let apply = |updates| rules.apply_session_updates(&cwd, &updates, |_, _| Ok(true));
    apply(json!([
        {"type":"addRules","destination":"session","behavior":"allow","rules":[
            {"toolName":"Write","ruleContent":"./allowed"},
            {"toolName":"Write","ruleContent":"./blocked"}
        ]},
        {"type":"addDirectories","destination":"session","directories":[root]}
    ]))
    .unwrap();
    let access = |file: &str| {
        let path = cwd.join(file);
        other.file_changes(&cwd, &path, &path, true)
    };
    assert!(access("allowed") == Access::Allow);
    assert!(access("blocked") == Access::Deny);
    assert_eq!(
        other.additional_directories(),
        vec![launch_root.clone(), root.clone()]
    );
    let invalid = apply(json!([
        {"type":"replaceRules","destination":"session","behavior":"allow","rules":[]},
        {"type":"addDirectories","destination":"session","directories":["missing-directory"]}
    ]));
    assert!(invalid.is_err());
    assert!(access("allowed") == Access::Allow);
    apply(json!([
        {"type":"replaceRules","destination":"session","behavior":"allow","rules":[
            {"toolName":"Write","ruleContent":"./replacement"}
        ]},
        {"type":"removeDirectories","destination":"session","directories":[root, launch_root]},
        {"type":"setMode","destination":"session","mode":"dontAsk"}
    ]))
    .unwrap();
    assert!(access("allowed") == Access::Deny);
    assert!(access("replacement") == Access::Allow);
    assert!(access("blocked") == Access::Deny);
    assert_eq!(other.additional_directories(), vec![launch_root]);
    assert_eq!(other.recorded_mode(), Some(ClaudePermissionMode::Manual));
    assert_eq!(other.active_mode(), Some(ClaudePermissionMode::DontAsk));
    apply(json!([
        {"type":"removeRules","destination":"session","behavior":"allow","rules":[
            {"toolName":"write","ruleContent":"./replacement"}
        ]}
    ]))
    .unwrap();
    assert!(access("replacement") == Access::Deny);
}

#[test]
fn deleting_a_session_rule_updates_effective_permissions() {
    let work = crate::tempdir().unwrap();
    let cwd = work.path();
    let rules = PermissionRules::default();
    let updates = json!([
        {"type":"addRules","destination":"session","behavior":"deny","rules":[
            {"toolName":"Read","ruleContent":"./one.txt"},
            {"toolName":"Read","ruleContent":"./two.txt"}
        ]}
    ]);
    rules
        .apply_session_updates(cwd, &updates, |_, _| Ok(true))
        .unwrap();
    assert!(!rules.permits_context_file(&cwd.join("one.txt")));
    rules
        .remove_session_rule(RuleBehavior::Deny, "Read(./one.txt)")
        .unwrap();
    assert!(rules.permits_context_file(&cwd.join("one.txt")));
    assert!(!rules.permits_context_file(&cwd.join("two.txt")));
}

#[test]
fn permission_inventory_filters_unapproved_workspace_rules_and_managed_layers() {
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path();
    let rules = PermissionRules::default();
    let file = json!({"permissions":{
        "allow":["Read(./approved.txt)","Read(./unapproved.txt)"],
        "ask":["Read(./review.txt)"],
        "deny":["Edit(./locked.txt)"]
    }});
    let approvals = json!({"allow":["Read(./approved.txt)"]});
    rules.replace_file_permissions(
        cwd.join(".claude/settings.json"),
        FilePermissions::compile(
            cwd,
            cwd,
            true,
            file.as_object().unwrap(),
            approvals.as_object().unwrap(),
        )
        .unwrap(),
    );
    let session = json!([
        {"type":"addRules","destination":"session","behavior":"allow","rules":[{"toolName":"Read","ruleContent":"./session.txt"}]},
        {"type":"addRules","destination":"session","behavior":"deny","rules":[{"toolName":"Read","ruleContent":"./session-denied.txt"}]}
    ]);
    rules
        .apply_session_updates(cwd, &session, |_, _| Ok(true))
        .unwrap();
    let entries = rules.listed_permission_rules();
    assert_eq!(entries.len(), 5);
    assert!(
        entries
            .iter()
            .any(|entry| entry.text == "Read(./approved.txt)"
                && matches!(entry.source, PermissionRuleSource::Settings(_)))
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry.behavior == RuleBehavior::Ask)
    );
    assert!(
        !entries
            .iter()
            .any(|entry| entry.text.contains("unapproved"))
    );
    let managed = json!({"permissions":{"allow":["Read(./managed.txt)"]}});
    rules.replace_managed_permissions(
        true,
        false,
        vec![
            FilePermissions::compile(cwd, cwd, false, managed.as_object().unwrap(), &Map::new())
                .unwrap(),
        ],
        None,
    );
    let entries = rules.listed_permission_rules();
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .any(|entry| entry.text == "Read(./managed.txt)"
                && matches!(entry.source, PermissionRuleSource::Managed))
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry.text == "Read(./session-denied.txt)"
                && matches!(entry.source, PermissionRuleSource::Session))
    );
}
