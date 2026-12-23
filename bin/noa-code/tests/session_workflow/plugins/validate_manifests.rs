use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn plugin_validate_workflow_paths_report_manifest_and_load_failures() {
    let workspace = Workspace::new();
    let manifest = workspace.path(".claude-plugin/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    let validate = |paths: Value| {
        let value = json!({
            "name":"fixture","version":"1.0.0","description":"Synthetic workflow plugin",
            "author":{"name":"Fixture"},"workflows":paths
        });
        std::fs::write(&manifest, value.to_string()).unwrap();
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .args(["plugin", "validate", ".", "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["success"], false);
        assert_eq!(result["provides"], Value::Null);
        result["manifest"]["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["path"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        validate(json!([
            "plain.js",
            "../escape.js",
            "/somewhere.js",
            "./missing"
        ])),
        [
            "workflows.0",
            "workflows.1",
            "workflows.2",
            "workflows[0]",
            "workflows[1]",
            "workflows[3]"
        ]
    );
    assert_eq!(
        validate(json!("../escape.js")),
        ["workflows", "workflows[0]"]
    );
    assert_eq!(
        validate(json!([42, "./missing", "plain.js"])),
        ["workflows", "workflows[1]", "workflows[2]"]
    );
}

#[test]
fn plugin_validate_reports_manifest_warnings_and_honors_strict_and_directory_profiles() {
    let workspace = Workspace::new();
    workspace.init_git();
    let manifest = workspace.path(".claude-plugin/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    let metadata = r#"{"name":"fixture","version":"1.0.0","description":"A fixture","author":{"name":"Author"},"license":"MIT","extraFlag":true}"#;
    std::fs::write(&manifest, metadata).unwrap();
    let validate = |target, flags: &[&str]| {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .args(["plugin", "validate", target, "--json"])
            .args(flags)
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert!(stderr.is_empty(), "{stderr}");
        let report: Value = serde_json::from_str(&stdout).unwrap();
        (output.status.code(), report)
    };

    let (status, normal) = validate(".", &[]);
    assert_eq!(status, Some(0));
    assert_eq!(normal["target"], manifest.to_str().unwrap());
    assert_eq!(normal["manifest"]["type"], "plugin");
    assert_eq!(normal["manifest"]["warnings"][0]["path"], "extraFlag");
    assert_eq!(normal["directory"]["findings"][0]["code"], "README_MISSING");
    let (status, strict) = validate(".claude-plugin/plugin.json", &["--strict"]);
    assert_eq!(status, Some(1));
    assert_eq!(strict["success"], false);
    assert_eq!(strict["manifest"], normal["manifest"]);
    let (status, directory) = validate(".", &["--profile", "directory"]);
    assert_eq!(status, Some(1));
    assert_eq!(directory["directory"]["profile"], "directory");
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), metadata);
}

#[test]
fn plugin_validate_checks_marketplace_entries_and_standalone_plugin_components() {
    let workspace = Workspace::new();
    let write = |relative: &str, content: &str| {
        let path = workspace.path(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write(
        ".claude-plugin/marketplace.json",
        r#"{"name":"fixtures","owner":{"name":"Author"},"plugins":[{"name":"local","source":"./local"},{"name":"remote","source":{"source":"github","repo":"fixture/example"}},{"name":"absent","source":"./absent"}]}"#,
    );
    write(
        "local/.claude-plugin/plugin.json",
        r#"{"name":"local","version":2}"#,
    );
    write("project/.claude/skills/hello/SKILL.md", "Hello");

    let validate = |target| {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .args(["plugins", "validate", "--strict", "--json", target])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{}", text(&output).1);
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };

    let market = validate(".");
    assert_eq!(market["manifest"]["type"], "marketplace");
    assert_eq!(market["manifest"]["errors"].as_array().unwrap().len(), 1);
    assert_eq!(
        market["manifest"]["errors"][0]["path"],
        "plugins[0] plugin.json → version"
    );
    let project = validate("project");
    assert!(project["manifest"].is_null());
    assert_eq!(project["contents"][0]["type"], "skill");
    assert_eq!(project["contents"][0]["warnings"][0]["path"], "frontmatter");
}

#[test]
fn plugin_validate_checks_mcp_configuration_without_starting_servers_or_reading_link_targets() {
    let workspace = Workspace::new();
    let manifest = workspace.path(".claude-plugin/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(
        &manifest,
        r#"{"name":"fixture","version":"1.0.0","description":"Local validation","author":{"name":"Author"},"mcpServers":"./servers.json"}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path("servers.json"),
        serde_json::json!({
            "mcpServers": {
                "local":{"command":"touch","args":[workspace.path("started"),"${user_config.missing}"]},
                "remote":{"type":"http","url":"http://example.test/mcp"},
                "bad":{"type":"sse","url":"not an absolute URL"},
                "placeholder":{"type":"http","url":""}
            }
        })
        .to_string(),
    )
    .unwrap();
    let outside = Workspace::new();
    std::fs::create_dir(outside.path("one")).unwrap();
    std::fs::write(outside.path("one/SKILL.md"), [0xff]).unwrap();
    std::os::unix::fs::symlink(outside.path("one"), workspace.path("skills")).unwrap();

    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args(["plugin", "validate", ".", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{}", text(&output).1);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["contents"][0]["warnings"][0]["path"], "directory");
    let mcp = &report["contents"][1];
    assert_eq!(mcp["type"], "mcp");
    assert_eq!(mcp["errors"].as_array().unwrap().len(), 2);
    assert_eq!(mcp["errors"][0]["path"], "mcpServers.bad.url");
    assert_eq!(mcp["errors"][1]["path"], "mcpServers.local.args[1]");
    assert_eq!(mcp["warnings"][0]["path"], "mcpServers.remote.url");
    assert_eq!(
        report["directory"]["findings"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["code"],
        "PRIVACY_URL_MISSING"
    );
    assert!(!workspace.path("started").exists());

    let output = noa_code_command(None, None)
        .current_dir(&outside.0)
        .args(["plugin", "validate", "one/SKILL.md", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{}", text(&output).1);
    assert!(output.stdout.is_empty());
    assert!(
        text(&output)
            .1
            .contains("Unexpected error during validation")
    );
}
