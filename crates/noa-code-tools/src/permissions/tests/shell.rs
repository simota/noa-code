use super::*;

#[test]
fn shell_grants_match_the_entire_command_and_do_not_override_ask() {
    let cwd = Path::new("/workspace");
    let mut rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    rules
        .add_allow_rules(cwd, cwd, ["Bash(printf ok)"])
        .unwrap();
    assert!(rules.shell_command_access("Bash", "printf ok") == Access::Allow);
    assert!(rules.shell_command_access("Bash", "printf okay") == Access::Ask);
    assert!(rules.shell_command_access("Bash", "printf ok && printf other") == Access::Ask);
    let settings = json!({"permissions":{"ask":["Bash"]}});
    rules
        .add_settings(cwd, cwd, true, settings.as_object().unwrap())
        .unwrap();
    assert!(rules.shell_command_access("Bash", "printf ok") == Access::Ask);
}

#[tokio::test]
async fn bash_pattern_grants_require_each_subcommand_to_match() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::DontAsk)).unwrap();
    rules
        .add_allow_rules(
            &cwd,
            &cwd,
            ["Bash(printf:*)", "Bash(tr a-z A-Z)", "Bash(test * text)"],
        )
        .unwrap();
    let bash = crate::Bash::new(PermissionMode::Full, |_| false, Default::default())
        .with_permission_rules(Arc::new(rules));
    let cx = noa_code_core::ToolContext { cwd };

    let output = bash
        .run(
            json!({"command":"test -n text && printf 'a; b\n' | tr a-z A-Z"}),
            &cx,
        )
        .await;
    assert!(!output.is_error, "{output:?}");
    assert!(output.content.contains("A; B"), "{output:?}");
    for command in [
        "printf okay && pwd",
        "printf okay || pwd",
        "printf okay |& pwd",
        "printf okay & pwd",
        "printf okay; pwd",
        "printf okay\npwd",
        "printf okay &&",
        "printf '%s' $(pwd)",
        "printf '%s' <(pwd)",
        "printf '%s' `pwd`",
        "printf okay > output.txt",
    ] {
        let out = bash.run(json!({"command":command}), &cx).await;
        assert_eq!(out.content, "denied by Claude Code settings", "{command}");
    }
    assert!(!cx.cwd.join("output.txt").exists());
}

#[tokio::test]
async fn bash_pattern_denial_overrides_a_grant_and_matches_compound_commands() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut rules = PermissionRules::default();
    rules
        .set_mode(Some(ClaudePermissionMode::BypassPermissions))
        .unwrap();
    let settings = json!({"permissions":{"allow":["Bash"],"deny":["Bash(touch *)"]}});
    rules
        .add_settings(&cwd, &cwd, false, settings.as_object().unwrap())
        .unwrap();
    let bash = crate::Bash::new(PermissionMode::Full, |_| false, Default::default())
        .with_permission_rules(Arc::new(rules));
    let cx = noa_code_core::ToolContext { cwd };
    let out = bash.run(json!({"command":"printf okay"}), &cx).await;
    assert!(!out.is_error, "{out:?}");
    for command in [
        "printf okay && touch marker",
        "printf '%s' \"$(touch marker)\"",
        "LABEL=value touch marker",
        "command -- touch marker",
    ] {
        let out = bash.run(json!({"command":command}), &cx).await;
        assert_eq!(out.content, "denied by Claude Code settings", "{command}");
    }
    assert!(!cx.cwd.join("marker").exists());
}

#[test]
fn bash_pattern_ask_applies_to_bash_and_monitor_without_disabling_them() {
    let cwd = Path::new("/workspace");
    let mut rules = PermissionRules::default();
    rules
        .set_mode(Some(ClaudePermissionMode::BypassPermissions))
        .unwrap();
    let settings = json!({"permissions":{"ask":["Bash(printf confirm *)"]}});
    rules
        .add_settings(cwd, cwd, true, settings.as_object().unwrap())
        .unwrap();
    assert!(rules.permits_tool("bash"));
    assert!(rules.permits_tool("Monitor"));
    for tool in ["Bash", "Monitor"] {
        assert!(rules.shell_command_access(tool, "printf confirm now") == Access::Ask);
        assert!(rules.shell_command_access(tool, "printf ready") == Access::Allow);
    }
}

#[test]
fn auto_mode_cleanup_suggests_ignored_and_destructive_shell_allows() {
    for rule in [
        "Bash (*)",
        "Bash(python*)",
        "Bash(/usr/bin/python3.12 *)",
        "Bash(timeout *)",
        "Bash(docker exec *)",
        "Bash(git *)",
        "Bash(git config *)",
        "Bash(npm run *)",
        "Bash(* --version)",
        "Bash($HOME/bin/*)",
        "Monitor",
    ] {
        assert_eq!(
            PermissionRules::auto_mode_allow_cleanup_reason(rule),
            Some("Ignored in auto mode")
        );
    }
    for rule in [
        "Bash(git reset --hard fixture)",
        "Bash(git clean -fd)",
        "Bash(rm fixture)",
    ] {
        assert_eq!(
            PermissionRules::auto_mode_allow_cleanup_reason(rule),
            Some("Allows a potentially destructive command")
        );
    }
    for rule in [
        "Bash(git status)",
        "Bash(git status:*)",
        "Bash(git log * main)",
        "Bash(npm test *)",
        "Bash(printf fixture-*)",
        "Bash(printf 'git reset --hard')",
        "Read",
    ] {
        assert_eq!(PermissionRules::auto_mode_allow_cleanup_reason(rule), None);
    }
}

#[test]
fn read_preapproval_only_suggests_literal_commands_needing_implicit_permission() {
    let cwd = Path::new("/workspace");
    let mut rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    for command in [
        "ls -la",
        "cat fixture.txt",
        "rg --no-config -n term fixture.txt",
    ] {
        assert!(rules.can_preapprove_read_command(command), "{command}");
    }
    for command in [
        "ls *",
        "ls > changed",
        "cat $(echo fixture.txt)",
        "cat fixture.txt && touch changed",
        "find . -exec touch changed ;",
        "sed -i '1d' fixture.txt",
        "echo private-argument",
        "rg --pre /bin/sh term fixture.txt",
        "rg -e --no-config fixture.txt",
    ] {
        assert!(!rules.can_preapprove_read_command(command), "{command}");
    }
    rules
        .add_settings(
            cwd,
            cwd,
            false,
            json!({
                "permissions":{
                    "allow":["Bash(ls -la)"],
                    "ask":["Bash(cat fixture.txt)"],
                    "deny":["Bash(head fixture.txt)"]
                }
            })
            .as_object()
            .unwrap(),
        )
        .unwrap();
    for command in ["ls -la", "cat fixture.txt", "head fixture.txt"] {
        assert!(!rules.can_preapprove_read_command(command), "{command}");
    }
    rules.set_mode(Some(ClaudePermissionMode::Auto)).unwrap();
    assert!(rules.can_preapprove_read_command("pwd"));
    rules.set_classify_all_shell(true);
    assert!(!rules.can_preapprove_read_command("pwd"));
}

#[test]
fn plan_shell_falls_back_to_manual_approval_and_honors_explicit_rules() {
    let cwd = Path::new("/workspace");
    let mut rules = PermissionRules::default();
    let settings = json!({"disableAutoMode":"disable", "permissions":{
        "ask":["Bash(cat confirm.txt)"], "deny":["Bash(cat private.txt)"]
    }});
    rules
        .add_settings(cwd, cwd, false, settings.as_object().unwrap())
        .unwrap();
    rules.set_mode(Some(ClaudePermissionMode::Plan)).unwrap();
    rules.configure_plan_shell(true, false);
    assert!(!rules.reviews_plan_shell());
    assert!(rules.shell_command_access("Bash", "cat fixture.txt") == Access::Allow);
    assert!(rules.shell_command_access("Bash", "pwd") == Access::Allow);
    assert!(rules.shell_command_access("Bash", "ls | wc -l") == Access::Allow);
    assert!(rules.shell_command_access("Bash", "printf fixture") == Access::Ask);
    assert!(rules.shell_command_access("Bash", "find . -delete") == Access::Ask);
    assert!(rules.shell_command_access("Bash", "pwd > fixture.txt") == Access::Ask);
    assert!(rules.shell_command_access("Bash", "cat confirm.txt") == Access::Ask);
    assert!(rules.shell_command_access("Bash", "cat private.txt") == Access::Deny);
    rules.configure_plan_shell(true, true);
    assert!(!rules.reviews_plan_shell());
    assert!(rules.shell_command_access("Bash", "printf fixture") == Access::Allow);
    assert!(rules.shell_command_access("Bash", "cat confirm.txt") == Access::Ask);
    assert!(rules.shell_command_access("Bash", "cat private.txt") == Access::Deny);
}

#[tokio::test]
async fn plan_pre_tool_approval_still_reviews_shell_writes() {
    let rules = PermissionRules::default();
    rules.configure_plan_shell(true, false);
    rules.set_mode(Some(ClaudePermissionMode::Plan)).unwrap();
    crate::hooks::with_tool_approval("bash".into(), async {
        assert!(rules.shell_command_access("Bash", "ls") == Access::Allow);
        assert!(rules.shell_command_access("Bash", "ls > fixture.txt") == Access::Review);
    })
    .await;
}

#[test]
fn monitor_uses_bash_rules_and_cannot_bypass_a_shell_deny() {
    let cwd = Path::new("/workspace");
    let mut rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    rules
        .add_allow_rules(cwd, cwd, ["Bash(printf ok)"])
        .unwrap();
    assert!(rules.shell_command_access("Monitor", "printf ok") == Access::Allow);
    assert!(rules.shell_command_access("Monitor", "printf other") == Access::Ask);
    rules.add_allow_rules(cwd, cwd, ["Monitor"]).unwrap();
    assert!(rules.shell_command_access("Monitor", "printf other") == Access::Allow);
    rules.set_mode(Some(ClaudePermissionMode::Auto)).unwrap();
    assert!(rules.shell_command_access("Monitor", "printf other") == Access::Review);
    let settings = json!({"permissions":{"deny":["Bash(rm *)"]}});
    rules
        .add_settings(cwd, cwd, false, settings.as_object().unwrap())
        .unwrap();
    assert!(rules.permits_tool("Monitor"));
    assert!(rules.shell_command_access("Monitor", "printf ok") == Access::Allow);
    assert!(rules.shell_command_access("Monitor", "rm fixture") == Access::Deny);
    let deny_all = json!({"permissions":{"deny":["Bash"]}});
    rules
        .add_settings(cwd, cwd, false, deny_all.as_object().unwrap())
        .unwrap();
    assert!(!rules.permits_tool("Monitor"));
}
