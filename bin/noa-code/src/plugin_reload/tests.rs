use std::collections::BTreeMap;
use std::sync::Mutex;

use noa_code_agent::InstructionSources;
use noa_code_core::StopReason;
use noa_code_tools::{PermissionMode, ProtectedPaths};

use super::*;
use crate::{
    agent_profiles, background_tasks, lsp, mcp, output_styles, plugins, print_input, settings,
    tool_selection,
};

#[tokio::test]
async fn managed_install_starts_in_background_and_finishes_after_the_first_request() {
    let install = PluginInstall::default();
    let (release, wait) = tokio::sync::oneshot::channel();
    let (ready, completion) = tokio::sync::oneshot::channel();
    let mut launch = std::pin::pin!(install.start(async move {
        wait.await.unwrap();
        ready.send(()).unwrap();
    }));
    let launched = std::future::poll_fn(|context| {
        std::task::Poll::Ready(std::future::Future::poll(launch.as_mut(), context))
    })
    .await;
    assert!(launched.is_ready());
    let mut finished = std::pin::pin!(install.finish(false));
    let before_release = std::future::poll_fn(|context| {
        std::task::Poll::Ready(std::future::Future::poll(finished.as_mut(), context))
    })
    .await;
    assert!(before_release.is_pending());
    release.send(()).unwrap();
    finished.await;
    completion.await.unwrap();
}

#[tokio::test]
async fn stopping_the_session_cancels_a_pending_plugin_install() {
    let install = PluginInstall::default();
    let (started, running) = tokio::sync::oneshot::channel();
    let (finished, completion) = tokio::sync::oneshot::channel();
    install
        .start(async move {
            started.send(()).unwrap();
            std::future::pending::<()>().await;
            finished.send(()).unwrap();
        })
        .await;
    running.await.unwrap();
    install.finish(true).await;
    assert!(completion.await.is_err());
}

#[tokio::test]
async fn completed_install_exposes_plugins_after_the_current_tool_turn() {
    let directory = noa_code_tools::tempdir().unwrap();
    let workspace = directory.path();
    let managed_dir = workspace.join("policy");
    let config = workspace.join("config");
    let market = workspace.join("market");
    let plugin = market.join("fixture");
    std::fs::create_dir(&managed_dir).unwrap();
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(market.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(plugin.join("skills/review")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"fixture"}"#,
    )
    .unwrap();
    std::fs::write(plugin.join("skills/review/SKILL.md"), "Review the fixture.").unwrap();
    std::fs::write(
        market.join(".claude-plugin/marketplace.json"),
        r#"{"name":"team","plugins":[{"name":"fixture","source":"./fixture"}]}"#,
    )
    .unwrap();
    std::fs::write(
        managed_dir.join("managed-settings.json"),
        serde_json::json!({
            "extraKnownMarketplaces":{"team":{"source":{"source":"directory","path":market},"autoUpdate":true}},
            "enabledPlugins":{"fixture@team":true},
        })
        .to_string(),
    )
    .unwrap();
    let sources = InstructionSources::default();
    let settings = settings::Settings::load_with_managed(
        workspace,
        Some(&config),
        sources,
        None,
        &managed_dir,
    )
    .unwrap();
    let rules = &settings.permissions;
    let directories = &settings.directories;
    let files = noa_code_tools::ContextFiles::new(workspace, &[], "skills");
    let agents = agent_profiles::Catalog::new(
        workspace.to_owned(),
        None,
        false,
        BTreeMap::new(),
        false,
        true,
        rules.clone(),
    );
    agents.refresh(&[]);
    let (mcp, _) = mcp::Catalog::default().start(
        workspace,
        rules,
        PermissionMode::ReadOnly,
        &tool_selection::Selection::defaults(),
        &settings.mcp,
        (|_| false, |_| false),
    );
    let styles = output_styles::Styles::load(
        workspace,
        None,
        (sources, false),
        &[],
        None,
        rules,
        &directories.system_update,
    );
    let install = PluginInstall::default();
    let background = background_tasks::Tasks::default();
    let reload = PluginReload {
        cwd: workspace,
        managed_plugins: &settings.managed_plugins,
        marketplace_removals: &[],
        install: &install,
        background: &background,
        roots: &[],
        archives: &[],
        config: Some(&config),
        sources,
        explicit: None,
        sdk_flag_settings: None,
        directories,
        rules,
        permissions: PermissionMode::WorkspaceWrite,
        protected: &ProtectedPaths::default(),
        files: &files,
        agents: &agents,
        styles: &styles,
        themes: None,
        monitors: None,
        language_servers: &lsp::Servers::default(),
        lsp_tool_enabled: true,
        skills_enabled: true,
        skill_listing_enabled: true,
        slash_commands: true,
        advisor_enabled: true,
        doctor_enabled: true,
        doctor_prompt_audit_enabled: true,
        mode: settings::LaunchMode::default(),
        interactive: true,
        trust_workspace: false,
        mcp: None,
        background_mcp: Some(&mcp),
        applied_enablement: Mutex::default(),
        sdk_sources: Mutex::default(),
        sdk_inventory: Mutex::default(),
    };
    let progress = background.begin_plugin_install();
    assert!(background.installing_plugins());
    let report = plugins::Catalog::reconcile_managed_plugins(
        workspace,
        Some(&config),
        sources,
        &settings,
        rules,
    )
    .await;
    assert!(report.errors.is_empty());
    assert!(report.changed);
    progress.complete(report.changed);
    assert!(!background.installing_plugins());
    assert!(background.needs_attention());
    assert!(
        !reload
            .activate_pending(Some(&StopReason::ToolUse), true)
            .await
    );
    assert!(!files.user_skill("fixture:review"));
    assert!(
        reload
            .activate_pending(Some(&StopReason::EndTurn), true)
            .await
    );
    assert!(files.user_skill("fixture:review"));
    assert!(
        !reload
            .activate_pending(Some(&StopReason::EndTurn), true)
            .await
    );

    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        serde_json::json!({
            "name":"fixture",
            "version":"2.0.0",
            "lspServers":{"fixture":{"command":"unused","extensionToLanguage":{".rs":"rust"}}},
            "mcpServers":{"docs":{"command":workspace.join("missing-fixture-server")}},
        })
        .to_string(),
    )
    .unwrap();
    background.events();
    let mut updates = tokio::task::JoinSet::new();
    reload.schedule_auto_update(&mut updates, std::time::Duration::from_secs(600));
    assert!(background.observing_plugin_changes());
    updates.abort_all();
    assert!(
        updates
            .join_next()
            .await
            .unwrap()
            .unwrap_err()
            .is_cancelled()
    );
    assert!(!background.observing_plugin_changes());
    assert!(!background.needs_attention());

    reload.schedule_auto_update(&mut updates, std::time::Duration::ZERO);
    updates.join_next().await.unwrap().unwrap();
    assert!(!background.observing_plugin_changes());
    assert!(
        !reload
            .activate_pending(Some(&StopReason::EndTurn), true)
            .await
    );
    assert!(matches!(
        background.events().as_slice(),
        [background_tasks::Event::PluginNotice(message)]
            if message == "Plugin updated: fixture · Run /reload-plugins to apply"
    ));
    assert!(!reload.language_servers.available());
    background.begin_plugin_install().complete(true);
    assert!(
        reload
            .activate_pending(Some(&StopReason::EndTurn), true)
            .await
    );
    assert!(!reload.language_servers.available());
    assert!(background.events().iter().any(|event| {
        matches!(event, background_tasks::Event::PluginNotice(message) if message.contains("/reload-plugins --force"))
    }));
    assert!(reload.reload(true, true).await.starts_with("Reloaded:"));
    assert!(reload.language_servers.available());
    assert!(mcp.metadata().0.is_empty());
    background.begin_plugin_install().complete(true);
    assert!(
        reload
            .activate_pending(Some(&StopReason::EndTurn), true)
            .await
    );
    assert!(mcp.metadata().0.is_empty());
    assert!(background.events().iter().any(|event| {
        matches!(event, background_tasks::Event::PluginNotice(message) if message.contains("Start a new session to apply"))
    }));
    background.begin_plugin_install().complete(true);
    assert!(reload.activate_pending(None, false).await);
    assert_eq!(mcp.metadata().0[0]["name"], "plugin:fixture:docs");

    std::fs::write(
        managed_dir.join("managed-settings.json"),
        r#"{"disableSideloadFlags":true}"#,
    )
    .unwrap();
    let request = print_input::PluginReloadRequest {
        add: vec![print_input::PluginSource {
            path: workspace.join("new-local-plugin"),
            skip_mcp: false,
        }],
        hold_on_cache_impact: false,
    };
    assert_eq!(
        reload.sdk_reload(request, false, &mcp).await.unwrap_err(),
        SDK_PLUGIN_SIDELOAD_DISABLED
    );
    assert!(reload.sdk_sources.lock().unwrap().is_empty());
    assert_eq!(mcp.metadata().0[0]["name"], "plugin:fixture:docs");

    let non_interactive = PluginReload {
        interactive: false,
        ..reload
    };
    background.begin_plugin_install().complete(true);
    assert!(
        !non_interactive
            .activate_pending(Some(&StopReason::EndTurn), true)
            .await
    );
    let enable_override =
        std::ffi::OsString::from(r#"{"env":{"CLAUDE_CODE_ENABLE_BACKGROUND_PLUGIN_REFRESH":"1"}}"#);
    let non_interactive_enabled = PluginReload {
        explicit: Some(enable_override.as_os_str()),
        ..non_interactive
    };
    assert!(
        non_interactive_enabled
            .activate_pending(Some(&StopReason::EndTurn), true)
            .await
    );
}
