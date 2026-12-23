use std::path::Path;

use noa_code_tools::SkillHooks;
use serde_json::{Map, json};

use crate::model_switch_hooks::PostSwitchOutput;
use crate::sdk_hooks::StartSource;

use super::hook_settings::HookLayer;
use super::*;

#[tokio::test]
async fn post_model_switch_uses_the_latest_ready_output_after_the_original_wait() {
    for previous_finishes in [true, false] {
        let directories = DirectorySettings::default();
        let (previous, pending) = tokio::sync::watch::channel(None);
        directories.set_post_model_switch(Some(pending));
        let mut request =
            std::pin::pin!(directories.take_post_model_switch(Duration::from_millis(50)));
        assert!(futures_util::poll!(&mut request).is_pending());

        let (latest, pending) = tokio::sync::watch::channel(None);
        directories.set_post_model_switch(Some(pending));
        latest.send_replace(Some(PostSwitchOutput {
            context: vec!["latest guidance".into()],
            ..PostSwitchOutput::default()
        }));
        if previous_finishes {
            previous.send_replace(Some(PostSwitchOutput {
                context: vec!["superseded guidance".into()],
                ..PostSwitchOutput::default()
            }));
        }

        assert_eq!(request.await.unwrap().context, ["latest guidance"]);
        assert!(
            directories
                .take_post_model_switch(Duration::ZERO)
                .await
                .is_none()
        );
    }
}

#[tokio::test]
async fn post_model_switch_leaves_unfinished_replacement_for_a_later_request() {
    let directories = DirectorySettings::default();
    let (previous, pending) = tokio::sync::watch::channel(None);
    directories.set_post_model_switch(Some(pending));
    let mut request = std::pin::pin!(directories.take_post_model_switch(Duration::from_millis(50)));
    assert!(futures_util::poll!(&mut request).is_pending());
    let (latest, pending) = tokio::sync::watch::channel(None);
    directories.set_post_model_switch(Some(pending));
    previous.send_replace(Some(PostSwitchOutput::default()));

    assert!(matches!(
        futures_util::poll!(&mut request),
        std::task::Poll::Ready(None)
    ));
    latest.send_replace(Some(PostSwitchOutput {
        context: vec!["delayed guidance".into()],
        ..PostSwitchOutput::default()
    }));
    assert_eq!(
        directories
            .take_post_model_switch(Duration::ZERO)
            .await
            .unwrap()
            .context,
        ["delayed guidance"]
    );
}

#[tokio::test]
async fn post_model_switch_wait_cannot_take_output_for_another_session() {
    let directories = DirectorySettings::default();
    let (previous, pending) = tokio::sync::watch::channel(None);
    directories.set_post_model_switch(Some(pending));
    let mut request = std::pin::pin!(directories.take_post_model_switch(Duration::from_millis(50)));
    assert!(futures_util::poll!(&mut request).is_pending());

    directories
        .start_session(None, Some("next-session"), false, true)
        .unwrap();
    let (_latest, pending) = tokio::sync::watch::channel(Some(PostSwitchOutput {
        context: vec!["another session's guidance".into()],
        ..PostSwitchOutput::default()
    }));
    directories.set_post_model_switch(Some(pending));
    previous.send_replace(Some(PostSwitchOutput::default()));

    assert!(request.await.is_none());
    assert_eq!(
        directories
            .take_post_model_switch(Duration::ZERO)
            .await
            .unwrap()
            .context,
        ["another session's guidance"]
    );
}

#[test]
fn switching_profile_memory_updates_prompt_and_access_across_directory_clones() {
    use crate::settings::Settings;
    use noa_code_agent::InstructionSources;
    use noa_code_tools::memory::MemoryDirectory;

    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path().canonicalize().unwrap();
    let project = cwd.join("project-memory");
    let launch = cwd.join("launch-memory");
    let next = cwd.join("next-memory");
    for (path, text) in [
        (&project, "Project preference."),
        (&launch, "Launch agent preference."),
        (&next, "Selected agent preference."),
    ] {
        std::fs::create_dir(path).unwrap();
        std::fs::write(path.join("MEMORY.md"), text).unwrap();
    }
    let json = json!({"autoMemoryEnabled":true,"autoMemoryDirectory":project});
    let sources = InstructionSources::default();
    let mut settings = Settings::load_with_managed(
        &cwd,
        None,
        sources,
        Some(("fixture".into(), json.as_object().unwrap().clone())),
        &cwd.join("policy"),
    )
    .unwrap();
    let loader = InstructionSettings::new(&cwd, None, &settings, sources, true, None)
        .unwrap()
        .with_profile_memory(Some(MemoryDirectory::new(&launch, false).unwrap()));
    settings
        .directories
        .configure_instructions(loader, 0..0, &[])
        .unwrap();
    let reader = settings.directories.clone();
    let check = |path: &Path, memory: &str| {
        let directory = reader
            .instructions()
            .unwrap()
            .active_memory_directory()
            .unwrap();
        assert_eq!(directory.path(), path);
        let system = reader.effective_system("Original prompt");
        let loaded = system.split("\n\nMEMORY.md\n\n").nth(1).unwrap();
        assert_eq!(loaded, memory);
    };
    check(&launch, "Launch agent preference.");
    settings
        .directories
        .set_profile_memory(Some(MemoryDirectory::new(&next, false).unwrap()));
    check(&next, "Selected agent preference.");
    settings.directories.set_profile_memory(None);
    check(&project, "Project preference.");
}

#[test]
fn switching_a_saved_agents_prompt_waits_for_compaction_and_preserves_instructions() {
    let directories = DirectorySettings::default();
    let saved = "Original agent\n\nRecorded instructions\n\nExplicit appendix";
    *directories.system_update.write().unwrap() = SystemPromptUpdate {
        range: "Original agent".len()..("Original agent\n\nRecorded instructions".len()),
        defer_main_agent_prefix: true,
        ..SystemPromptUpdate::default()
    };
    directories.set_main_agent_prefix("Replacement agent".into());
    assert_eq!(directories.effective_system(saved), saved);
    directories.promote_main_agent_prefix();
    assert_eq!(
        directories.effective_system(saved),
        "Replacement agent\n\nRecorded instructions\n\nExplicit appendix"
    );
    directories.set_main_agent_prefix("Default agent".into());
    assert_eq!(
        directories.effective_system(saved),
        "Default agent\n\nRecorded instructions\n\nExplicit appendix"
    );
}

#[test]
fn post_tool_batch_alone_initializes_a_print_session_id() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let settings = json!({"hooks":{"PostToolBatch":[{"hooks":[
        {"type":"command","command":"cat"}
    ]}]}});
    let mut hooks = DirectorySettings::default();
    hooks.configure_hooks(settings.as_object().unwrap(), true, cwd);
    hooks
        .start_session(Some(&cwd.join("transcript.jsonl")), None, false, true)
        .unwrap();
    assert!(hooks.session_id().is_some_and(|id| !id.is_empty()));
}

#[tokio::test]
async fn managed_only_hook_policy_keeps_managed_hooks_and_exact_forced_plugin_ids_on_reload() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path();
    let ordinary = json!({"hooks":{"UserPromptSubmit":[{"hooks":[
        {"type":"command", "command":"printf 'ordinary'"}
    ]}]}});
    let admin = json!({"parentSettingsBehavior":"merge",
        "enabledPlugins":{"fixture@managed":true},
        "hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"printf 'admin'"}]}]}
    });
    let admin_path = cwd.join("managed-settings.json");
    std::fs::write(&admin_path, admin.to_string()).unwrap();
    let parent = json!({"disableAllHooks":true, "allowedHttpHookUrls":[]});
    let policy = super::super::managed::PluginPolicy::read_with_parent(
        cwd,
        Some(Arc::new(
            super::super::managed::ParentSettings::from_object(parent.as_object().unwrap()),
        )),
    )
    .unwrap();
    assert!(
        policy
            .applied_parent()
            .unwrap()
            .get("allowedHttpHookUrls")
            .is_none()
    );
    let layers = [HookLayer {
        values: Arc::new(ordinary.as_object().unwrap().clone()),
        directory: cwd,
        trusted: true,
        source: ("Project settings", None),
    }];
    let directories = DirectorySettings::default();
    let plugins: Vec<_> = ["managed", "other"]
        .into_iter()
        .map(|market| {
            let root = cwd.join(market);
            std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
            std::fs::create_dir_all(root.join("hooks")).unwrap();
            std::fs::write(
                root.join(".claude-plugin/plugin.json"),
                r#"{"name":"fixture"}"#,
            )
            .unwrap();
            std::fs::write(
                root.join("hooks/hooks.json"),
                json!({"hooks":{"UserPromptSubmit":[{"hooks":[
                    {"type":"command","command":format!("printf '{market}'")}
                ]}]}})
                .to_string(),
            )
            .unwrap();
            noa_code_tools::LocalPlugin::load_installed_hooks(&root, "fixture", &Default::default())
                .unwrap()
                .with_id(format!("fixture@{market}"))
        })
        .collect();
    directories.set_plugin_hooks(&plugins, cwd);
    let commands = async || {
        let mut output = Vec::new();
        for hook in directories.turn_hooks(PROMPT, "fixture") {
            let ConfiguredHook::Command(hook, _) = hook else {
                panic!("expected a command hook")
            };
            output.push(hook.worktree_event(cwd, b"{}").await.unwrap());
        }
        output
    };

    directories.replace_hook_settings(cwd, &layers, &policy);
    assert_eq!(commands().await, ["admin", "managed"]);
    assert!(!directories.hooks_disabled());

    let mut admin = admin;
    admin["parentSettingsBehavior"] = json!("first-wins");
    std::fs::write(&admin_path, admin.to_string()).unwrap();
    directories.replace_hook_settings(cwd, &layers, &policy.reload().unwrap());
    assert_eq!(commands().await, ["ordinary", "admin", "managed", "other"]);
}

#[test]
fn sdk_flags_cannot_replace_a_managed_http_hook() {
    let mut directories = DirectorySettings::default();
    let cwd = Path::new(".");
    let managed = json!({"hooks":{"SessionStart":[{"hooks":[{
        "type":"http","url":"https://hooks.example.test/start","onFailure":"block"
    }]}]}});
    directories.configure_managed_hooks(managed.as_object().unwrap(), cwd);
    directories.replace_flag_hooks(
        cwd,
        json!({"SessionStart":[{"hooks":[{
            "type":"http","url":"https://hooks.example.test/start","onFailure":"continue"
        }]}]}),
    );
    let hooks: Vec<_> = directories.start_hooks(StartSource::Startup).collect();
    assert_eq!(hooks.len(), 1);
    assert!(hooks[0].blocks_on_failure());
}

#[test]
fn prompt_hooks_register_only_on_supported_events() {
    let mut directories = DirectorySettings::default();
    let handler = json!([{"hooks":[{"type":"prompt","prompt":"Review $ARGUMENTS"}]}]);
    let settings = json!({"hooks":{"UserPromptSubmit":handler,"SessionStart":handler}});
    directories.configure_hooks(settings.as_object().unwrap(), true, Path::new("."));

    assert!(directories.has_prompt_hooks());
    assert_eq!(directories.start_hooks(StartSource::Startup).count(), 0);
}

#[test]
fn activated_skill_hooks_follow_trust_and_policy_and_do_not_duplicate() {
    let project = Path::new("/workspace");
    let hooks = json!({"UserPromptExpansion":[{"matcher":"^audit$","hooks":[{
        "type":"command","command":"./guard.sh"
    }]}]});
    let skill = SkillHooks {
        name: "guard".into(),
        origin: noa_code_tools::SkillOrigin::File(project.join(".claude/skills/guard/SKILL.md")),
        source: "projectSettings",
        root: project.to_owned(),
        plugin_id: None,
        plugin_options: None,
        definitions: hooks.as_object().unwrap().clone(),
    };
    let untrusted = DirectorySettings::default();
    untrusted.register_skill_hooks(&skill, project, None);
    assert!(!untrusted.has_prompt_hooks());

    let mut trusted = DirectorySettings::with_workspace_hook_trust(true);
    trusted.register_skill_hooks(&skill, project, None);
    trusted.register_skill_hooks(&skill, project, None);
    assert_eq!(trusted.turn_hooks(PROMPT_EXPANSION, "audit").count(), 1);
    assert_eq!(trusted.turn_hooks(PROMPT_EXPANSION, "other").count(), 0);
    let catalog = trusted.hook_catalog();
    assert_eq!(&*catalog[0].source, "Skill /guard");
    assert_eq!(catalog[0].location.as_deref(), Some(skill.origin.path()));

    trusted.lock_settings_hooks();
    assert!(!trusted.has_prompt_hooks());
    let plugin = SkillHooks {
        source: "plugin",
        origin: noa_code_tools::SkillOrigin::File(project.join("plugin/skills/guard/SKILL.md")),
        plugin_options: Some(Arc::default()),
        ..skill
    };
    trusted.register_skill_hooks(&plugin, project, None);
    assert!(trusted.has_prompt_hooks());
    trusted.start_session(None, None, false, false).unwrap();
    assert!(trusted.hook_catalog().is_empty());
}

#[tokio::test]
async fn skill_once_hooks_disappear_from_the_catalog_and_rearm_on_invocation() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let definitions = json!({"UserPromptExpansion":[{"matcher":"^audit$","hooks":[{
        "type":"command","command":"printf fixture","once":true
    }]}]});
    let mut settings = DirectorySettings::with_workspace_hook_trust(true);
    settings.configure_hooks(
        &Map::from_iter([("hooks".into(), definitions.clone())]),
        true,
        cwd,
    );
    let skill = SkillHooks {
        name: "guard".into(),
        origin: noa_code_tools::SkillOrigin::File(cwd.join(".claude/skills/guard/SKILL.md")),
        source: "projectSettings",
        root: cwd.to_owned(),
        plugin_id: None,
        plugin_options: None,
        definitions: definitions.as_object().unwrap().clone(),
    };
    settings.register_skill_hooks(&skill, cwd, None);
    let catalog = settings.hook_catalog();
    assert_eq!(catalog.len(), 2);
    assert!(!catalog[0].details().contains("\"once\""));
    assert!(catalog[1].details().contains("\"once\": true"));
    let hooks: Vec<_> = settings.turn_hooks(PROMPT_EXPANSION, "audit").collect();
    for hook in hooks {
        let result = hook
            .command_event(cwd, b"{}", PROMPT_EXPANSION, |_| true)
            .await
            .unwrap();
        assert_eq!(result["hookSpecificOutput"]["additionalContext"], "fixture");
    }
    assert_eq!(settings.hook_catalog().len(), 1);
    assert_eq!(settings.turn_hooks(PROMPT_EXPANSION, "audit").count(), 1);
    settings.register_skill_hooks(&skill, cwd, None);
    assert_eq!(settings.hook_catalog().len(), 2);
    assert_eq!(settings.turn_hooks(PROMPT_EXPANSION, "audit").count(), 2);
}

#[test]
fn status_command_requires_workspace_trust_and_obeys_managed_hooks() {
    let cwd = Path::new("/workspace");
    let ordinary = json!({"statusLine":{"type":"command","command":"printf ordinary"}});
    let managed = json!({"statusLine":{"type":"command","command":"printf managed"}});
    let disabled = json!({"disableAllHooks":true});
    let mut untrusted = DirectorySettings::default();
    untrusted.configure_hooks(ordinary.as_object().unwrap(), true, cwd);
    assert!(untrusted.status_command().is_none());

    let mut trusted = DirectorySettings::with_workspace_hook_trust(true);
    trusted.start_session(None, None, false, false).unwrap();
    trusted.configure_hooks(ordinary.as_object().unwrap(), true, cwd);
    assert!(trusted.status_command().is_some());
    assert!(trusted.session_id().is_none());
    trusted.start_session(None, None, false, false).unwrap();
    assert!(trusted.session_id().is_some_and(|id| !id.is_empty()));
    trusted.configure_hooks(disabled.as_object().unwrap(), true, cwd);
    assert!(trusted.status_command().is_none());
    trusted.configure_managed_hooks(managed.as_object().unwrap(), cwd);
    assert!(trusted.status_command().is_some());
    trusted.configure_managed_hooks(disabled.as_object().unwrap(), cwd);
    assert!(trusted.status_command().is_none());
}

#[test]
fn file_suggestion_follows_the_status_line_gates() {
    let cwd = Path::new("/workspace");
    let ordinary = json!({"fileSuggestion":{"type":"command","command":"./index.sh"}});
    let managed = json!({"fileSuggestion":{"type":"command","command":"./managed.sh"}});
    let disabled = json!({"disableAllHooks":true});
    let mut untrusted = DirectorySettings::default();
    untrusted.configure_hooks(ordinary.as_object().unwrap(), true, cwd);
    assert!(untrusted.file_suggestion().is_none());

    let mut trusted = DirectorySettings::with_workspace_hook_trust(true);
    trusted.configure_hooks(ordinary.as_object().unwrap(), true, cwd);
    let expected = crate::file_suggestion::FileSuggestion::from_config(&ordinary["fileSuggestion"]);
    assert!(trusted.file_suggestion().as_deref() == expected.as_ref());
    trusted.configure_hooks(disabled.as_object().unwrap(), true, cwd);
    assert!(trusted.file_suggestion().is_none());
    trusted.configure_managed_hooks(managed.as_object().unwrap(), cwd);
    let expected = crate::file_suggestion::FileSuggestion::from_config(&managed["fileSuggestion"]);
    assert!(trusted.file_suggestion().as_deref() == expected.as_ref());
}

#[test]
fn hook_catalog_describes_applied_sources_without_exposing_http_configuration_values() {
    let cwd = Path::new("/workspace");
    let user = Path::new("/profile/settings.json");
    let project = cwd.join(".claude/settings.json");
    let mut directories = DirectorySettings::default();
    let personal = json!({
        "hooks": {"PreToolUse": [{"matcher":"Bash","hooks":[
            {"type":"command","command":"./audit.sh","args":["--check"],"timeout":2},
            {"type":"http","url":"https://hooks.example.test/audit?test=fixture-query",
             "headers":{"Authorization":"fixture-header"}}
        ]}]}
    });
    directories.configure_named_hooks(
        personal.as_object().unwrap(),
        true,
        cwd,
        ("User settings", Some(user)),
    );
    let denied_project = json!({"hooks":{"Stop":[{"hooks":[
        {"type":"command","command":"./untrusted.sh"}
    ]}]}});
    directories.configure_named_hooks(
        denied_project.as_object().unwrap(),
        false,
        cwd,
        ("Project settings", Some(&project)),
    );
    let catalog = directories.hook_catalog();
    assert_eq!(catalog.len(), 2);
    assert_eq!(directories.disabled_hook_count(), None);
    assert_eq!(catalog[0].event, "PreToolUse");
    assert_eq!(catalog[0].matcher, "Bash");
    assert_eq!(catalog[0].location.as_deref(), Some(user));
    assert!(catalog[0].details().contains("./audit.sh"));
    assert!(catalog[0].details().contains("--check"));
    let details = catalog[1].details();
    assert!(details.contains("https://hooks.example.test/audit"));
    assert!(!details.contains("fixture-query"));
    assert!(!details.contains("fixture-header"));

    let managed = json!({"hooks":{"Stop":[{"hooks":[
        {"type":"command","command":"./managed.sh"}
    ]}]}});
    directories.configure_managed_hooks(managed.as_object().unwrap(), cwd);
    let disabled = json!({"disableAllHooks":true});
    directories.configure_named_hooks(
        disabled.as_object().unwrap(),
        true,
        cwd,
        ("User settings", Some(user)),
    );
    let catalog = directories.hook_catalog();
    assert_eq!(catalog.len(), 1);
    assert_eq!(directories.disabled_hook_count(), Some(2));
    assert_eq!(&*catalog[0].source, "Managed settings");
    assert!(catalog[0].details().contains("./managed.sh"));
}

#[test]
fn user_hook_disable_does_not_turn_off_a_managed_http_hook() {
    let mut directories = DirectorySettings::default();
    let local = json!({
        "disableAllHooks": true,
        "allowedHttpHookUrls": [],
        "hooks": {"SessionStart": [{"hooks": [{"type":"command","command":"pwd"}]}]},
    });
    let managed = json!({
        "allowedHttpHookUrls": ["https://hooks.example.test/*"],
        "hooks": {"SessionStart": [{"hooks": [
            {"type":"http","url":"https://hooks.example.test/start"}
        ]}]},
    });
    let cwd = Path::new(".");
    directories.configure_hooks(local.as_object().unwrap(), true, cwd);
    directories.configure_managed_hooks(managed.as_object().unwrap(), cwd);
    assert_eq!(
        directories
            .start_hooks(StartSource::Startup)
            .map(|hook| hook.kind())
            .collect::<Vec<_>>(),
        ["HTTP"]
    );
    directories.configure_managed_hooks(json!({"disableAllHooks":true}).as_object().unwrap(), cwd);
    assert!(!directories.has_start_hooks(StartSource::Startup));
}

#[test]
fn directory_hook_configuration_excludes_project_commands_and_deduplicates_trusted_commands() {
    let trusted = json!({
        "hooks": {"DirectoryAdded": [{"hooks": [{"type":"command","command":"cat"}]}]}
    });
    let project = json!({
        "hooks": {"DirectoryAdded": [{"hooks": [{"type":"command","command":"pwd"}]}]}
    });
    let mut settings = DirectorySettings::default();
    settings.configure_hooks(project.as_object().unwrap(), false, Path::new("."));
    assert!(!settings.enabled());
    settings.configure_hooks(trusted.as_object().unwrap(), true, Path::new("."));
    settings.configure_hooks(trusted.as_object().unwrap(), true, Path::new("."));
    assert!(settings.enabled());
    assert_eq!(
        settings.hook_settings.read().unwrap().commands.hooks.len(),
        2
    );
    settings.configure_hooks(
        json!({"disableAllHooks": true}).as_object().unwrap(),
        true,
        Path::new("."),
    );
    assert!(!settings.enabled());
}
