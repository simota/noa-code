use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::InstructionSources;
use noa_code_tools::{PermissionMode, mcp};
use serde_json::{Value, json};

use crate::mcp::catalog::Catalog;
use crate::mcp::definition::Definition;
use crate::mcp::server_settings::ServerSettings;
use crate::settings::Settings;
use crate::tool_selection::Selection;

#[tokio::test]
async fn connection_batch_sizes_separate_local_and_remote_concurrency() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let root = workspace.path();
    let policy = crate::settings::managed::PluginPolicy::default();
    let settings = Settings::load_with_policy(
        root,
        None,
        InstructionSources::default(),
        Some((
            std::ffi::OsString::new(),
            json!({"env":{
                "MCP_SERVER_CONNECTION_BATCH_SIZE":"2",
                "MCP_REMOTE_SERVER_CONNECTION_BATCH_SIZE":"4",
                "CLAUDE_CODE_MCP_ALLOWLIST_ENV":"1"
            }})
            .as_object()
            .unwrap()
            .clone(),
        )),
        policy,
    )
    .unwrap();

    let default_catalog = Catalog::default();
    let (default_connections, _) = default_catalog.start(
        root,
        &Arc::default(),
        PermissionMode::ReadOnly,
        &Selection::defaults(),
        &ServerSettings::default(),
        (|_| false, |_| false),
    );
    let default_policy = default_connections.policy.as_ref().unwrap();
    assert_eq!(default_policy.local_slots.available_permits(), 3);
    assert_eq!(default_policy.remote_slots.available_permits(), 20);
    assert!(!default_policy.allowlist_stdio_env);

    let local_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let local_peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let make_delayed = |active: Arc<std::sync::atomic::AtomicUsize>,
                        peak: Arc<std::sync::atomic::AtomicUsize>| {
        Arc::new(move || -> Box<dyn mcp::Connector> {
            struct DelayedConnector {
                active: Arc<std::sync::atomic::AtomicUsize>,
                peak: Arc<std::sync::atomic::AtomicUsize>,
            }
            impl mcp::Connector for DelayedConnector {
                fn open(&self) -> mcp::IoFuture<'_, Box<dyn mcp::Transport>> {
                    let active = self.active.clone();
                    let peak = self.peak.clone();
                    Box::pin(async move {
                        let current = active.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        peak.fetch_max(current, std::sync::atomic::Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        active.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                        Err(std::io::Error::other("fixture complete"))
                    })
                }
            }
            Box::new(DelayedConnector {
                active: active.clone(),
                peak: peak.clone(),
            })
        })
    };

    let mut local_catalog = Catalog::default().with_environment(&settings);
    local_catalog.test_connector = Some(make_delayed(local_active.clone(), local_peak.clone()));
    for index in 0..4 {
        local_catalog.definitions.insert(
            format!("stdio{index}"),
            Definition::new(json!({"command":"sh"}), "local", false).unwrap(),
        );
    }
    let (local_connections, mut tasks) = local_catalog.start(
        root,
        &Arc::default(),
        PermissionMode::ReadOnly,
        &Selection::defaults(),
        &ServerSettings::default(),
        (|_| false, |_| false),
    );
    assert!(
        local_connections
            .policy
            .as_ref()
            .unwrap()
            .allowlist_stdio_env
    );
    while tasks.join_next().await.is_some() {}
    assert_eq!(local_peak.load(std::sync::atomic::Ordering::SeqCst), 2);

    let remote_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let remote_peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut remote_catalog = Catalog::default().with_environment(&settings);
    remote_catalog.test_connector = Some(make_delayed(remote_active.clone(), remote_peak.clone()));
    for index in 0..4 {
        remote_catalog.definitions.insert(
            format!("remote{index}"),
            Definition::new(
                json!({"type":"http","url":"https://example.invalid/mcp"}),
                "local",
                false,
            )
            .unwrap(),
        );
    }
    let (_, mut tasks) = remote_catalog.start(
        root,
        &Arc::default(),
        PermissionMode::ReadOnly,
        &Selection::defaults(),
        &ServerSettings::default(),
        (|_| false, |_| false),
    );
    while tasks.join_next().await.is_some() {}
    assert_eq!(remote_peak.load(std::sync::atomic::Ordering::SeqCst), 4);
}

#[tokio::test]
async fn startup_wait_ms_controls_non_interactive_first_turn_wait() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let root = workspace.path();
    let make_catalog = |delay_ms: u64, name: &str| {
        let mut catalog = Catalog {
            test_connector: Some(Arc::new(move || -> Box<dyn mcp::Connector> {
                struct SlowConnector(u64);
                impl mcp::Connector for SlowConnector {
                    fn open(&self) -> mcp::IoFuture<'_, Box<dyn mcp::Transport>> {
                        let delay = self.0;
                        Box::pin(async move {
                            tokio::time::sleep(Duration::from_millis(delay)).await;
                            Err(std::io::Error::other("slow fixture done"))
                        })
                    }
                }
                Box::new(SlowConnector(delay_ms))
            })),
            ..Catalog::default()
        };
        catalog.definitions.insert(
            name.into(),
            Definition::new(json!({"command":"sh"}), "local", false).unwrap(),
        );
        catalog
    };

    let load_settings = |layer: Value| {
        Settings::load_with_policy(
            root,
            None,
            InstructionSources::default(),
            Some((
                std::ffi::OsString::new(),
                layer.as_object().unwrap().clone(),
            )),
            crate::settings::managed::PluginPolicy::default(),
        )
        .unwrap()
    };

    let skip_settings = load_settings(json!({"env":{"CLAUDE_CODE_MCP_STARTUP_WAIT_MS":"0"}}));
    let (connections, _tasks) = make_catalog(400, "slow").start(
        root,
        &skip_settings.permissions,
        PermissionMode::ReadOnly,
        &Selection::defaults(),
        &skip_settings.mcp,
        (|_| false, |_| false),
    );
    let started = std::time::Instant::now();
    connections
        .wait_for_startup(&skip_settings, true, false, true)
        .await;
    assert!(started.elapsed() < Duration::from_millis(200));
    assert_eq!(connections.get("slow").unwrap().state, "pending");

    let wait_settings = load_settings(json!({"env":{"CLAUDE_CODE_MCP_STARTUP_WAIT_MS":"800"}}));
    let (connections, _tasks) = make_catalog(120, "slow").start(
        root,
        &wait_settings.permissions,
        PermissionMode::ReadOnly,
        &Selection::defaults(),
        &wait_settings.mcp,
        (|_| false, |_| false),
    );
    connections
        .wait_for_startup(&wait_settings, true, false, true)
        .await;
    assert_eq!(connections.get("slow").unwrap().state, "failed");

    let named_settings = load_settings(json!({
        "env":{"CLAUDE_CODE_MCP_STARTUP_WAIT_MS":"0"},
        "permissions":{"allow":["mcp__named__*"]}
    }));
    let (connections, _tasks) = make_catalog(150, "named").start(
        root,
        &named_settings.permissions,
        PermissionMode::ReadOnly,
        &Selection::defaults(),
        &named_settings.mcp,
        (|_| false, |_| false),
    );
    connections
        .wait_for_startup(&named_settings, true, false, true)
        .await;
    assert_eq!(connections.get("named").unwrap().state, "failed");
}
