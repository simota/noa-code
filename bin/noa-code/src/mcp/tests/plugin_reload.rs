use std::collections::BTreeSet;
use std::sync::Arc;

use noa_code_tools::{LocalPlugin, PermissionMode, PermissionRules};
use serde_json::{Value, json};

use crate::mcp::catalog::Catalog;
use crate::mcp::definition::Definition;
use crate::mcp::plugin_reload::PluginReloadMode;
use crate::mcp::server_settings::ServerSettings;
use crate::mcp::*;
use crate::tool_selection::Selection;

#[test]
fn plugin_endpoint_matching_normalizes_urls_without_merging_distinct_resources() {
    let endpoint = |kind, url| {
        Definition::new(json!({"type":kind,"url":url}), "plugin", false)
            .unwrap()
            .connection_endpoint()
    };
    let direct = endpoint("http", "https://example.invalid/mcp").unwrap();
    let alias = endpoint("sse", "HTTPS://EXAMPLE.invalid:443/mcp/").unwrap();
    assert!(direct == alias);
    for url in [
        "https://example.invalid:8443/mcp",
        "https://example.invalid/mcp?scope=alternate",
        "https://example.invalid/another/mcp",
    ] {
        assert!(endpoint("http", url).is_some_and(|other| direct != other));
    }
    assert!(endpoint("http", "").is_none());
}

#[tokio::test]
async fn plugin_reload_reuses_endpoint_precedence_and_checks_cache_impact() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let root = workspace.path();
    let script = root.join("server.sh");
    std::fs::write(&script, PROFILE_MCP_FIXTURE).unwrap();
    let definition = json!({"command":"sh","args":[script,"started-once"]});
    let plugin = root.join("plugin");
    let manifest = plugin.join(".claude-plugin/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(
        &manifest,
        json!({"name":"sample","mcpServers":{"alias":definition}}).to_string(),
    )
    .unwrap();
    let rules = Arc::new(PermissionRules::default());
    let (plugins, errors) = LocalPlugin::discover(&[plugin], &rules, |_, default| default);
    assert!(errors.is_empty(), "{errors:?}");
    let mut catalog = Catalog::default();
    catalog.definitions.insert(
        "direct".into(),
        Definition::new(definition, "user", false).unwrap(),
    );
    let settings = ServerSettings::default();
    let connections = catalog
        .connect(
            root,
            &rules,
            PermissionMode::Full,
            &Selection::defaults(),
            &settings,
            (|_| false, |_| false),
        )
        .await;
    assert!(
        connections
            .get("direct")
            .is_some_and(|entry| entry.state == "connected")
    );

    let (count, failed) = connections
        .reload_plugins(&plugins, root, &settings, PluginReloadMode::replace(true))
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(failed.is_empty() && connections.get("plugin:sample:alias").is_none());
    let toggle = json!({"subtype":"mcp_toggle","serverName":"direct","enabled":false});
    assert!(
        connections
            .begin_connection_change(&toggle, true)
            .unwrap()
            .is_none()
    );

    let blocked = connections
        .reload_plugins(&plugins, root, &settings, PluginReloadMode::replace(true))
        .await
        .unwrap_err();
    assert_eq!(
        blocked.added,
        BTreeSet::from(["plugin:sample:alias".into()])
    );
    let (count, failed) = connections
        .reload_plugins(&plugins, root, &settings, PluginReloadMode::replace(false))
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert!(failed.is_empty());
    assert!(
        connections
            .get("plugin:sample:alias")
            .is_some_and(|entry| entry.state == "connected")
    );
    assert_eq!(
        std::fs::read_to_string(root.join("started")).unwrap(),
        "started-once\nstarted-once\n"
    );
}

#[tokio::test]
async fn plugin_reload_guards_pending_tool_changes_and_preserves_other_connections() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let root = workspace.path();
    let plugin = root.join("plugin");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    let manifest = plugin.join(".claude-plugin/plugin.json");
    let rules = Arc::new(PermissionRules::default());
    let load = |servers: Value| {
        std::fs::write(
            &manifest,
            json!({"name":"sample","mcpServers":servers}).to_string(),
        )
        .unwrap();
        let (plugins, errors) =
            LocalPlugin::discover(std::slice::from_ref(&plugin), &rules, |_, default| default);
        assert!(errors.is_empty(), "{errors:?}");
        plugins
    };
    let definition = json!({"command":root.join("missing-program")});
    let old = load(json!({
        "keep":definition,
        "old":definition,
    }));
    let mut catalog = Catalog::default();
    catalog.definitions.insert(
        "manual".into(),
        Definition::new(definition.clone(), "local", false).unwrap(),
    );
    catalog.add_plugins(&old, root);
    catalog
        .disabled
        .extend(["manual", "plugin_sample_keep", "plugin_sample_old"].map(str::to_owned));
    let settings = ServerSettings::default();
    let (connections, _) = catalog.start(
        root,
        &rules,
        PermissionMode::ReadOnly,
        &Selection::defaults(),
        &settings,
        (|_| false, |_| false),
    );
    let manual = connections.get("manual").unwrap();
    let keep = connections.get("plugin_sample_keep").unwrap();
    let next = load(json!({"keep":definition, "new":definition, "denied":definition}));
    let mut settings = settings;
    settings.add(
        json!({"deniedMcpServers":[{"serverName":"plugin:sample:denied"}]})
            .as_object()
            .unwrap(),
        true,
    );
    let warning = connections
        .reload_plugins(&next, root, &settings, PluginReloadMode::replace(true))
        .await
        .unwrap_err()
        .notice();
    assert!(warning.contains("plugin:sample:new"), "{warning}");
    assert!(warning.contains("/reload-plugins --force"), "{warning}");
    assert!(connections.get("plugin_sample_old").is_some());
    assert!(connections.get("plugin_sample_new").is_none());

    let (count, errors) = connections
        .reload_plugins(&next, root, &settings, PluginReloadMode::replace(false))
        .await
        .unwrap();
    assert_eq!(count, 2);
    assert!(errors.contains_key("plugin:sample:new"), "{errors:?}");
    assert!(connections.get("plugin_sample_old").is_none());
    assert!(connections.get("plugin_sample_denied").is_none());
    assert!(Arc::ptr_eq(&manual, &connections.get("manual").unwrap()));
    assert!(Arc::ptr_eq(
        &keep,
        &connections.get("plugin_sample_keep").unwrap()
    ));
    assert_eq!(
        connections.get("plugin_sample_new").unwrap().state,
        "failed"
    );
}
