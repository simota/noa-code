use std::collections::{BTreeMap, BTreeSet};

use noa_code_agent::InstructionSources;
use noa_code_core::{Tool, ToolContext};
use noa_code_tools::PermissionMode;
use serde_json::json;

use crate::mcp::catalog::{Catalog, ProfileAccess, ProfileServers};
use crate::mcp::explicit_servers::ExplicitServers;
use crate::mcp::*;
use crate::settings::Settings;
use crate::tool_selection::Selection;

#[tokio::test]
async fn profile_mcp_respects_admission_and_releases_only_its_own_connections() {
    let area = noa_code_tools::tempdir().unwrap();
    let cwd = area.path();
    let script = cwd.join("mcp-fixture.sh");
    std::fs::write(&script, PROFILE_MCP_FIXTURE).unwrap();
    let server = |name| json!({"type":"stdio","command":"sh","args":[script,name]});
    let layer = json!({"deniedMcpServers":[{"serverName":"blocked"}]});
    let settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::default(),
        Some(("fixture".into(), layer.as_object().unwrap().clone())),
        &cwd.join("managed"),
    )
    .unwrap();
    let catalog = Catalog::from_explicit(
        ExplicitServers::read(
            &[json!({"mcpServers":{"shared":server("parent")}})
                .to_string()
                .into()],
            false,
        )
        .unwrap(),
    )
    .with_profile_access(ProfileAccess::ExplicitOnly);
    let parent = catalog
        .connect(
            cwd,
            &settings.permissions,
            PermissionMode::Full,
            &Selection::defaults(),
            &settings.mcp,
            (|_| true, |_| true),
        )
        .await;
    let entries = [
        json!("shared"),
        json!({"shared":server("collision")}),
        json!({"private":server("private")}),
        json!({"blocked":server("blocked")}),
    ];
    let profile = |trusted, explicit| ProfileServers {
        entries: &entries,
        trusted,
        explicit,
        workspace: None,
    };
    assert!(
        parent
            .profile_scope(profile(false, true), cwd, &settings)
            .await
            .is_none()
    );
    assert!(
        parent
            .profile_scope(profile(true, false), cwd, &settings)
            .await
            .is_none()
    );
    let started = cwd.join("started");
    assert_eq!(std::fs::read_to_string(&started).unwrap(), "parent\n");

    let scope = parent
        .profile_scope(profile(true, true), cwd, &settings)
        .await
        .unwrap();
    let tools = scope.model_tools(Some(&parent));
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].spec().name, "mcp__private__lookup");
    let context = ToolContext {
        cwd: cwd.to_owned(),
    };
    let output = tools[0].run(json!({}), &context).await;
    assert!(!output.is_error, "{}", output.content);
    assert!(output.content.contains("scoped result"));
    let parent_tools = parent.model_tools();
    assert_eq!(parent_tools.len(), 1);
    assert_eq!(parent_tools[0].spec().name, "mcp__shared__lookup");
    drop(scope);
    assert!(!tools[0].available());
    assert!(parent_tools[0].available());
    assert_eq!(
        std::fs::read_to_string(started).unwrap(),
        "parent\nprivate\n"
    );
}

#[tokio::test]
async fn overlapping_mcp_profiles_share_only_the_common_server_until_the_last_user_finishes() {
    let area = noa_code_tools::tempdir().unwrap();
    let cwd = area.path();
    let script = cwd.join("mcp-fixture.sh");
    std::fs::write(&script, PROFILE_MCP_FIXTURE).unwrap();
    let server = |name: &str| json!({(name):{"command":"sh","args":[script,name]}});
    let settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::default(),
        None,
        &cwd.join("managed"),
    )
    .unwrap();
    let parent = Catalog::default()
        .connect(
            cwd,
            &settings.permissions,
            PermissionMode::Full,
            &Selection::defaults(),
            &settings.mcp,
            (|_| true, |_| true),
        )
        .await;
    let left = [server("shared"), server("left")];
    let right = [server("shared"), server("right")];
    let trusted = |entries| ProfileServers {
        entries,
        trusted: true,
        explicit: true,
        workspace: None,
    };
    let (left_scope, right_scope) = tokio::join!(
        parent.profile_scope(trusted(&left), cwd, &settings),
        parent.profile_scope(trusted(&right), cwd, &settings),
    );
    let left_scope = left_scope.unwrap();
    let right_scope = right_scope.unwrap();
    let started = cwd.join("started");
    let counts = || {
        let started = std::fs::read_to_string(&started).unwrap();
        let mut names: Vec<_> = started.lines().map(str::to_owned).collect();
        names.sort();
        names
    };
    assert_eq!(counts(), ["left", "right", "shared"]);
    let denied = ProfileServers {
        trusted: false,
        ..trusted(&right)
    };
    assert!(parent.profile_scope(denied, cwd, &settings).await.is_none());
    let left_tools: BTreeMap<_, _> = left_scope
        .model_tools(None)
        .into_iter()
        .map(|tool| (tool.spec().name, tool))
        .collect();
    let right_tools: BTreeMap<_, _> = right_scope
        .model_tools(None)
        .into_iter()
        .map(|tool| (tool.spec().name, tool))
        .collect();
    assert_eq!(left_tools.len(), 2);
    assert_eq!(right_tools.len(), 2);
    drop(left_scope);
    assert!(!left_tools["mcp__left__lookup"].available());
    let shared = &right_tools["mcp__shared__lookup"];
    let cx = ToolContext {
        cwd: cwd.to_owned(),
    };
    let output = shared.run(json!({}), &cx).await;
    assert!(!output.is_error, "{}", output.content);
    assert!(output.content.contains("scoped result"));
    drop(right_scope);
    assert!(!shared.available());
    assert!(!right_tools["mcp__right__lookup"].available());
    assert!(parent.model_tools().is_empty());

    let fresh = parent
        .profile_scope(trusted(&left[..1]), cwd, &settings)
        .await
        .unwrap();
    assert_eq!(fresh.server_names(), BTreeSet::from(["shared".into()]));
    assert_eq!(counts(), ["left", "right", "shared", "shared"]);
    assert!(!shared.available());
}

#[tokio::test]
async fn mcp_profiles_with_different_definitions_or_working_directories_open_separately() {
    let area = noa_code_tools::tempdir().unwrap();
    let cwd = area.path();
    let other = cwd.join("other");
    std::fs::create_dir(&other).unwrap();
    let script = cwd.join("mcp-fixture.sh");
    std::fs::write(&script, PROFILE_MCP_FIXTURE).unwrap();
    let settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::default(),
        None,
        &cwd.join("managed"),
    )
    .unwrap();
    let parent = Catalog::default()
        .connect(
            cwd,
            &settings.permissions,
            PermissionMode::Full,
            &Selection::defaults(),
            &settings.mcp,
            (|_| true, |_| true),
        )
        .await;
    let original = [json!({"private":{"command":"sh","args":[script,"original"]}})];
    let changed = [json!({"private":{"command":"sh","args":[script,"changed"]}})];
    let trusted = |entries| ProfileServers {
        entries,
        trusted: true,
        explicit: true,
        workspace: None,
    };
    let first = parent
        .profile_scope(trusted(&original), cwd, &settings)
        .await
        .unwrap();
    let second = parent
        .profile_scope(trusted(&changed), cwd, &settings)
        .await
        .unwrap();
    let third = parent
        .profile_scope(trusted(&original), &other, &settings)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(cwd.join("started")).unwrap(),
        "original\nchanged\n"
    );
    assert_eq!(
        std::fs::read_to_string(other.join("started")).unwrap(),
        "original\n"
    );
    assert_eq!(first.server_names(), second.server_names());
    assert_eq!(first.server_names(), third.server_names());
    let [tool]: [Box<dyn Tool>; 1] = second.model_tools(None).try_into().ok().unwrap();
    drop(first);
    assert!(tool.available());
    drop(second);
    assert!(!tool.available());
    assert!(third.model_tools(None)[0].available());
}
