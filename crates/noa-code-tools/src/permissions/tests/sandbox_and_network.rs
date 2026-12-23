use super::*;

#[test]
fn sandbox_startup_requirement_respects_managed_and_repository_precedence() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path();
    let rules = PermissionRules::default();
    let compile = |sandbox: Value, repository| {
        let layer = json!({"sandbox":sandbox});
        FilePermissions::compile(
            cwd,
            cwd,
            repository,
            layer.as_object().unwrap(),
            &Map::new(),
        )
        .unwrap()
    };
    rules.replace_file_permissions(
        cwd.join("user.json"),
        compile(json!({"enabled":true,"failIfUnavailable":true}), false),
    );
    rules.replace_file_permissions(
        cwd.join("project.json"),
        compile(json!({"failIfUnavailable":false}), true),
    );
    assert!(!rules.sandbox_settings().fail_if_unavailable());
    rules.set_explicit_permissions(compile(json!({"allowUnsandboxedCommands":false}), false));
    assert!(rules.sandbox_settings().fail_if_unavailable());
    rules.replace_managed_permissions(
        false,
        false,
        vec![compile(json!({"failIfUnavailable":false}), false)],
        None,
    );
    assert!(!rules.sandbox_settings().fail_if_unavailable());
}

#[test]
fn required_sandbox_keeps_repository_write_grants_out_of_the_shell_policy() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let project = root.join("project");
    let user = root.join("user-output");
    let repository = root.join("repo-output");
    for directory in [&project, &user, &repository] {
        fs::create_dir(directory).unwrap();
    }
    let rules = PermissionRules::default();
    let compile = |layer: Value, workspace, trusted| {
        FilePermissions::compile_with_workspace_grants(
            &project,
            &project,
            workspace,
            layer.as_object().unwrap(),
            &Map::new(),
            trusted,
        )
        .unwrap()
    };
    let grant =
        |path: &Path| json!({"sandbox":{"enabled":true,"filesystem":{"allowWrite":[path]}}});
    let user_settings = compile(grant(&user), false, false);
    let project_file = project.join("settings.json");
    rules.replace_file_permissions(root.join("user.json"), user_settings);
    rules.replace_file_permissions(
        project_file.clone(),
        compile(grant(&repository), true, false),
    );
    rules.update_file_sandbox(
        project_file.clone(),
        &[(SandboxControl::Enabled, Some(true))],
    );
    assert_eq!(
        rules.sandbox_settings().write_paths().collect::<Vec<_>>(),
        [&user]
    );
    rules.replace_file_permissions(project_file, compile(grant(&repository), true, true));
    assert_eq!(
        rules.sandbox_settings().write_paths().collect::<Vec<_>>(),
        [&user, &repository]
    );
    rules.set_explicit_permissions(compile(
        json!({"sandbox":{"allowUnsandboxedCommands":false}}),
        false,
        false,
    ));
    assert_eq!(
        rules.sandbox_settings().write_paths().collect::<Vec<_>>(),
        [&user]
    );
}

#[test]
fn automatic_network_commands_respect_shell_and_network_restrictions() {
    let cwd = Path::new("/workspace");
    let command = "gh 'pr' 'view' '--json' 'url,state' '--' 'topic'";
    assert!(PermissionRules::default().permits_automatic_network_command(command));
    for settings in [
        json!({"permissions":{"deny":["Bash(gh pr view *)"]}}),
        json!({"permissions":{"ask":["Bash(gh pr view *)"]}}),
        json!({"sandbox":{"enabled":true}}),
        json!({"sandbox":{"network":{"deniedDomains":["api.github.com"]}}}),
        json!({"sandbox":{"network":{"allowManagedDomainsOnly":true}}}),
    ] {
        let mut rules = PermissionRules::default();
        rules
            .add_settings(cwd, cwd, false, settings.as_object().unwrap())
            .unwrap();
        assert!(
            !rules.permits_automatic_network_command(command),
            "{settings}"
        );
    }
}

#[tokio::test]
async fn web_domain_rules_keep_bare_denials_and_require_confirmation_for_matching_hosts() {
    let cwd = Path::new("/workspace");
    let mut rules = PermissionRules::default();
    let trusted = json!({"permissions":{"allow":["WebFetch","WebSearch"]}});
    let project = json!({"permissions":{
        "deny":["WebSearch","WebFetch(domain:blocked.example)"],
        "ask":["WebFetch(domain:*.confirm.example)"],
        "allow":["WebFetch(domain:untrusted.example)"]
    }});
    rules
        .add_settings(cwd, cwd, false, trusted.as_object().unwrap())
        .unwrap();
    rules
        .add_settings(cwd, cwd, true, project.as_object().unwrap())
        .unwrap();
    assert!(!rules.permits_tool("WebSearch"));
    assert!(rules.permits_tool("WebFetch"));
    for (host, allowed) in [
        ("blocked.example", false),
        ("sub.blocked.example", true),
        ("confirm.example", true),
        ("deep.sub.confirm.example", false),
        ("other.example", true),
    ] {
        let target = format!("https://{host}/faq");
        let input = json!({"url":target,"prompt":"FAQ"});
        let access = rules
            .approve_web_tool(WebTool::Fetch, &target, Some(host), |_| false, &input)
            .await;
        assert_eq!(access.is_ok(), allowed, "{host}");
    }

    let mut untrusted = PermissionRules::default();
    untrusted
        .add_settings(cwd, cwd, true, project.as_object().unwrap())
        .unwrap();
    let input = json!({"url":"https://untrusted.example","prompt":"FAQ"});
    assert!(
        untrusted
            .approve_web_tool(
                WebTool::Fetch,
                "https://untrusted.example",
                Some("untrusted.example"),
                |_| false,
                &input,
            )
            .await
            .is_err()
    );
}

#[test]
fn restricted_fetch_redirects_require_an_explicit_domain_grant() {
    let cwd = Path::new("/workspace");
    let mut rules = PermissionRules::default();
    rules
        .add_cli_allow_rules(cwd, ["WebFetch(domain:docs.example)"])
        .unwrap();
    assert!(rules.permits_web_fetch_redirect(Some("www.docs.example")));

    rules.restrict_file_tools_to_workspace(cwd.to_owned());
    assert!(rules.permits_web_fetch_redirect(Some("DOCS.EXAMPLE.")));
    assert!(!rules.permits_web_fetch_redirect(Some("www.docs.example")));
    assert!(!rules.permits_web_fetch_redirect(Some("docs.example.other")));

    rules
        .add_cli_allow_rules(cwd, ["WebFetch(domain:*.docs.example)"])
        .unwrap();
    assert!(rules.permits_web_fetch_redirect(Some("www.docs.example")));
    let settings = json!({"permissions":{"deny":["WebFetch(domain:www.docs.example)"]}});
    rules
        .add_settings(cwd, cwd, false, settings.as_object().unwrap())
        .unwrap();
    assert!(!rules.permits_web_fetch_redirect(Some("www.docs.example")));
}

#[tokio::test]
async fn web_fetch_wildcards_respect_label_boundaries_and_rule_priority() {
    let cwd = Path::new("/workspace");
    let mut rules = PermissionRules::default();
    let settings = json!({"permissions":{
        "allow":["WebFetch( domain:Docs.*. )", "WebFetch(domain:*.api-*.example.*)"],
        "ask":["WebFetch(domain:docs.p*)"],
        "deny":["WebFetch(domain:docs.*et)"]
    }});
    rules
        .add_settings(cwd, cwd, false, settings.as_object().unwrap())
        .unwrap();
    for (host, allow_without_prompt, allow_with_prompt) in [
        ("DOCS.ORG.", true, true),
        ("docs.pub", false, true),
        ("docs.pet", false, false),
        ("docs.unrelated.org", false, true),
        ("deep.dev.api-eu.example.net", true, true),
        ("dev.api-.example.net", true, true),
        ("api-eu.example.net", false, true),
        ("dev.api-eu.example.unrelated.net", false, true),
    ] {
        let target = format!("https://{host}/faq");
        let input = json!({"url":target,"prompt":"FAQ"});
        let without_prompt = rules
            .approve_web_tool(WebTool::Fetch, &target, Some(host), |_| false, &input)
            .await;
        let with_prompt = rules
            .approve_web_tool(WebTool::Fetch, &target, Some(host), |_| true, &input)
            .await;
        assert_eq!(without_prompt.is_ok(), allow_without_prompt, "{host}");
        assert_eq!(with_prompt.is_ok(), allow_with_prompt, "{host}");
    }
    assert!(!rules.permits_web_replacement(WebTool::Fetch, Some("docs.pub"), true));
    assert!(!rules.permits_web_replacement(WebTool::Fetch, Some("docs.net"), false));
}

#[test]
fn web_fetch_exports_only_sandbox_compatible_domains_to_monitor() {
    let mut network = ManagedMonitorNetwork::default();
    network.add_settings(&json!({
        "sandbox":{"network":{"allowManagedDomainsOnly":true}},
        "permissions":{
            "allow":["WebFetch", "WebFetch(domain:docs.*)", "WebFetch( domain:*.feed.test. )"],
            "deny":["WebFetch(domain:blocked.feed.test)", "WebFetch(domain:api-*.feed.test)"]
        }
    }));
    assert!(network.permits("api-eu.feed.test", 443));
    assert!(!network.permits("blocked.feed.test", 443));
    assert!(!network.permits("feed.test", 443));
    assert!(!network.permits("docs.test", 443));
    network.add_settings(&json!({"permissions":{"deny":["WebFetch(domain:*)"]}}));
    assert!(!network.permits("api-eu.feed.test", 443));
}

#[test]
fn sandbox_paths_and_settings_anchors_apply_to_context_and_edits() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path().canonicalize().unwrap();
    let user = cwd.join("user");
    fs::create_dir_all(&user).unwrap();
    fs::create_dir_all(cwd.join(".claude/skills/hidden")).unwrap();
    fs::create_dir_all(cwd.join(".claude/skills/visible")).unwrap();
    fs::write(
        cwd.join(".claude/skills/hidden/SKILL.md"),
        "---\ndescription: hidden\n---\nhidden body",
    )
    .unwrap();
    fs::write(cwd.join(".claude/skills/visible/SKILL.md"), "visible body").unwrap();
    fs::write(cwd.join("notes.md"), "forbidden guide").unwrap();
    let mut rules = PermissionRules::default();
    let user_settings = json!({"permissions":{"deny":["Read(/guide.md)"]}});
    rules
        .add_settings(&cwd, &user, false, user_settings.as_object().unwrap())
        .unwrap();
    let repo_settings = json!({"sandbox":{"enabled":true,"filesystem":{"denyRead":[".claude/skills/hidden","notes.md"],"denyWrite":["protected"]}}});
    rules
        .add_settings(&cwd, &cwd, true, repo_settings.as_object().unwrap())
        .unwrap();
    assert!(!rules.can_use_shell());
    assert!(!rules.permits_context_file(&user.join("guide.md")));
    assert!(rules.permits_context_file(&cwd.join("guide.md")));
    assert!(
        rules.file_changes(
            &cwd,
            &cwd.join("protected/file"),
            &cwd.join("protected/file"),
            true
        ) == Access::Deny
    );
    let context = ContextFiles::with_permission_rules(
        &cwd,
        &["notes.md".into()],
        Some("skills"),
        None,
        Arc::new(rules),
    );
    assert!(context.load_skill("hidden").is_err());
    assert_eq!(context.load_skill("visible").unwrap(), "visible body");
    assert!(!context.summary().contains("notes.md"));
}

#[cfg(target_os = "macos")]
#[test]
fn a_glob_sandbox_denial_without_a_seatbelt_regex_keeps_bash_off() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path();
    for pattern in ["./a[b", "./x/[!]"] {
        let layer = json!({"sandbox":{"enabled":true,"filesystem":{"denyRead":[pattern]}}});
        let rules = PermissionRules::default();
        rules.replace_file_permissions(
            cwd.join("settings.json"),
            FilePermissions::compile(cwd, cwd, false, layer.as_object().unwrap(), &Map::new())
                .unwrap(),
        );
        assert!(!rules.can_use_bash(), "{pattern}");
    }
}
