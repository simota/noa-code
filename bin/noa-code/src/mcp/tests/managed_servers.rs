use std::path::Path;

use noa_code_agent::InstructionSources;
use serde_json::json;

use crate::mcp::catalog::Catalog;
use crate::mcp::explicit_servers::ExplicitServers;
use crate::settings::Settings;

fn load(cwd: &Path, user: &Path, managed: &Path) -> Settings {
    Settings::load_with_managed(cwd, Some(user), InstructionSources::ALL, None, managed).unwrap()
}

#[test]
fn managed_allowlist_lock_ignores_allowlists_outside_managed_settings() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let (cwd, user, managed) = (
        fixture.path().join("work"),
        fixture.path().join("user"),
        fixture.path().join("managed"),
    );
    for directory in [&cwd, &user, &managed] {
        std::fs::create_dir(directory).unwrap();
    }
    std::fs::write(
        user.join("settings.json"),
        r#"{"allowedMcpServers":[{"serverName":"personal"}],"deniedMcpServers":[{"serverName":"github"}]}"#,
    )
    .unwrap();
    let stdio = json!({"type":"stdio","command":"fixture"});
    let admits = |settings: &Settings, name| settings.mcp.admission.allows(name, &stdio);
    let policy = managed.join("managed-settings.json");
    std::fs::write(
        &policy,
        r#"{"allowedMcpServers":[{"serverName":"github"},{"serverName":"search"}]}"#,
    )
    .unwrap();
    let settings = load(&cwd, &user, &managed);
    assert!(admits(&settings, "personal"));
    assert!(admits(&settings, "search"));
    assert!(!admits(&settings, "github"));
    std::fs::write(
        &policy,
        r#"{"allowManagedMcpServersOnly":true,"allowedMcpServers":[{"serverName":"github"},{"serverName":"search"}]}"#,
    )
    .unwrap();
    let settings = load(&cwd, &user, &managed);
    assert!(!admits(&settings, "personal"));
    assert!(admits(&settings, "search"));
    assert!(!admits(&settings, "github"));
    std::fs::write(&policy, r#"{"allowManagedMcpServersOnly":true}"#).unwrap();
    let settings = load(&cwd, &user, &managed);
    assert!(admits(&settings, "unlisted"));
}

#[test]
fn managed_servers_come_only_from_managed_settings_and_replace_user_entries() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let (cwd, user, managed) = (
        fixture.path().join("work"),
        fixture.path().join("user"),
        fixture.path().join("managed"),
    );
    for directory in [&cwd, &user, &managed, &managed.join("managed-settings.d")] {
        std::fs::create_dir(directory).unwrap();
    }
    std::fs::write(
        user.join("settings.json"),
        r#"{"managedMcpServers":{"personal":{"type":"http","url":"https://personal.example.invalid/mcp"}}}"#,
    )
    .unwrap();
    std::fs::write(
        managed.join("managed-settings.json"),
        json!({"managedMcpServers":{
            "search":{"type":"http","url":"https://old.example.invalid/mcp"},
            "events":{"type":"sse","url":"https://events.example.invalid/sse","headers":{"X-Team":"fixture"}},
            "plain":{"type":"http","url":"http://plain.example.invalid/mcp"},
            "local":{"type":"stdio","command":"fixture"},
            "untyped":{"url":"https://untyped.example.invalid/mcp"}
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        managed.join("managed-settings.d/10-search.json"),
        r#"{"managedMcpServers":{"search":{"type":"http","url":"https://search.example.invalid/mcp"}}}"#,
    )
    .unwrap();
    let settings = load(&cwd, &user, &managed);
    let servers = settings.managed_plugins.managed_mcp_servers();
    assert_eq!(
        servers.keys().collect::<Vec<_>>(),
        ["events", "search"],
        "{servers:?}"
    );
    let mut catalog = Catalog::from_explicit(
        ExplicitServers::read(
            &[
                json!({"mcpServers":{"search":{"type":"stdio","command":"personal"}}})
                    .to_string()
                    .into(),
            ],
            false,
        )
        .unwrap(),
    );
    catalog.add_managed(servers);
    let search = &catalog.definitions["search"];
    assert_eq!(search.source, "managed");
    assert_eq!(search.value["url"], "https://search.example.invalid/mcp");
    assert!(catalog.definitions.contains_key("events"));
    assert!(!catalog.definitions.contains_key("personal"));
}
