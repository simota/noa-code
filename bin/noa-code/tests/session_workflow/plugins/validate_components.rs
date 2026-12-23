use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn plugin_validate_slash_command_is_unavailable_in_print_mode() {
    let output = noa_code(None, &["-p", "/plugin validate ."], "");
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(
        text(&output).0.trim(),
        "/plugin isn't available in this environment."
    );
}

#[test]
fn plugin_validate_lists_theme_style_and_bin_components() {
    let workspace = Workspace::new();
    for (path, text) in [
        (
            ".claude-plugin/plugin.json",
            r#"{"name":"fixture","version":"1.0.0","description":"A fixture","author":{"name":"Fixture"}}"#,
        ),
        (
            "themes/ocean.json",
            r#"{"name":"Ocean colors","base":"dark"}"#,
        ),
        ("themes/.hidden.json", "{}"),
        ("themes/broken.json", "{"),
        ("themes/not-an-object.json", "null"),
        ("themes/nested/not-a-theme.json", "{}"),
        (
            "output-styles/mine.md",
            "---\nname: A named style\n---\nAnswer briefly.",
        ),
        ("output-styles/nested/plain.MD", "Write in paragraphs."),
        ("output-styles/empty.md", ""),
        ("output-styles/notes.txt", "Ignore this."),
        ("bin/hello", "#!/bin/sh\nprintf 'hello\\n'"),
        ("bin/.readme", "A regular file"),
        ("bin/subdirectory/another", "Ignore this."),
    ] {
        let path = workspace.path(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args(["plugin", "validate", ".", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let provides = &report["provides"];
    assert_eq!(
        provides["themes"],
        json!(["fixture:.hidden", "fixture:ocean"])
    );
    assert_eq!(
        provides["outputStyles"],
        json!(["fixture:A named style", "fixture:empty", "fixture:plain.MD"])
    );
    assert_eq!(provides["bin"], json!([".readme", "hello"]));
    assert_eq!(report["contents"], json!([]));
}

#[test]
#[cfg(unix)]
fn plugin_validate_follows_local_theme_and_style_links_without_reading_outside() {
    let workspace = Workspace::new();
    let outside = Workspace::new();
    for (path, content) in [
        (
            ".claude-plugin/plugin.json",
            r#"{"name":"fixture","version":"1.0.0","description":"A fixture","author":{"name":"Fixture"}}"#,
        ),
        ("themes/source.json", "{}"),
        ("output-styles/source.md", "A style."),
    ] {
        let path = workspace.path(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    std::fs::write(outside.path("source.json"), "{}").unwrap();
    std::fs::write(
        outside.path("source.md"),
        "---\nname: Outside\n---\nA style.",
    )
    .unwrap();
    for (target, link) in [
        (workspace.path("themes/source.json"), "themes/alias.json"),
        (
            workspace.path("output-styles/source.md"),
            "output-styles/alias.md",
        ),
        (workspace.path("output-styles"), "output-styles/cycle"),
        (outside.path("source.json"), "themes/outside.json"),
        (outside.path("source.md"), "output-styles/outside.md"),
    ] {
        std::os::unix::fs::symlink(target, workspace.path(link)).unwrap();
    }
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args(["plugin", "validate", ".", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["provides"]["themes"],
        json!(["fixture:alias", "fixture:source"])
    );
    assert_eq!(
        report["provides"]["outputStyles"],
        json!(["fixture:alias", "fixture:source"])
    );
}

#[test]
fn plugin_validate_uses_configured_theme_and_style_paths_instead_of_defaults() {
    let workspace = Workspace::new();
    let manifest = workspace.path(".claude-plugin/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    for (path, text) in [
        ("themes/default.json", "{}"),
        ("output-styles/default.md", "A default style."),
        ("alternates/one.theme", "{}"),
        ("alternates/styles/one.md", "---\nname: Shared\n---\nOne."),
        ("alternates/another.md", "---\nname: Shared\n---\nTwo."),
    ] {
        let path = workspace.path(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    std::fs::write(
        &manifest,
        r#"{"name":"fixture","version":"1.0.0","description":"A fixture","author":{"name":"Fixture"},
        "experimental":{"themes":"./alternates/one.theme"},"themes":"./legacy-path",
        "outputStyles":["./alternates/styles","./alternates/another.md"]}"#,
    ).unwrap();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args(["plugin", "validate", ".", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["provides"]["themes"], json!(["fixture:one.theme"]));
    assert_eq!(
        report["provides"]["outputStyles"],
        json!(["fixture:Shared"])
    );
    assert_eq!(report["manifest"]["warnings"][0]["path"], "themes");
    assert!(
        report["manifest"]["warnings"][0]["message"]
            .as_str()
            .unwrap()
            .contains("experimental.themes")
    );
}

#[test]
fn plugin_validate_reports_invalid_theme_and_style_manifest_paths() {
    let workspace = Workspace::new();
    let manifest = workspace.path(".claude-plugin/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(
        &manifest,
        r#"{"name":"fixture","version":"1.0.0","description":"A fixture","author":{"name":"Fixture"},
        "outputStyles":["bare","./missing"],"experimental":{"themes":"../outside"}}"#,
    ).unwrap();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args(["plugin", "validate", ".", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let errors = report["manifest"]["errors"].as_array().unwrap();
    assert_eq!(
        errors
            .iter()
            .map(|error| error["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "outputStyles.0",
            "experimental.themes",
            "outputStyles[0]",
            "outputStyles[1]",
            "experimental.themes"
        ]
    );
    assert_eq!(report["provides"], Value::Null);
}

#[test]
fn plugin_validate_lists_monitor_commands_without_running_them() {
    let workspace = Workspace::new();
    let manifest = workspace.path(".claude-plugin/plugin.json");
    let monitors = workspace.path("monitors/monitors.json");
    let alternative = workspace.path("config/qa.json");
    let skill = workspace.path("skills/check/SKILL.md");
    for path in [&manifest, &monitors, &alternative, &skill] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    std::fs::write(
        &skill,
        "---\ndescription: Check status\n---\nCheck status.\n",
    )
    .unwrap();
    let first =
        json!({"name":"z-log","command":"touch monitor-ran","description":"Default monitor"});
    let second = json!({
        "name":"a-log","command":"printf ready","description":"Alternate monitor",
        "when":"on-skill-invoke:fixture:check"
    });
    std::fs::write(&monitors, json!([first, second]).to_string()).unwrap();
    std::fs::write(&alternative, json!([second]).to_string()).unwrap();
    let plugin = json!({
        "name":"fixture","description":"Monitor fixture","version":"1.0.0","author":{"name":"Test"}
    });
    let validate = |manifest_overrides: Value| {
        let mut manifest_config = plugin.clone();
        manifest_config
            .as_object_mut()
            .unwrap()
            .extend(manifest_overrides.as_object().unwrap().clone());
        std::fs::write(&manifest, manifest_config.to_string()).unwrap();
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .args(["plugin", "validate", ".", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["contents"], json!([]));
        report
    };
    let default = validate(json!({}));
    assert_eq!(
        default["provides"]["monitors"],
        json!([
            {"name":"z-log","command":"touch monitor-ran"},
            {"name":"a-log","command":"printf ready"}
        ])
    );
    assert_eq!(
        default["hosts"]["unread"],
        json!([
            {"kind":"monitors","name":"z-log","reason":"process"},
            {"kind":"monitors","name":"a-log","reason":"process"},
            {"kind":"skills","name":"fixture:check","reason":"process"}
        ])
    );

    let alternate = validate(json!({
        "experimental":{"monitors":"./config/qa.json"},"monitors":"./ignored.json"
    }));
    assert_eq!(
        alternate["provides"]["monitors"],
        json!([{"name":"a-log","command":"printf ready"}])
    );
    assert_eq!(alternate["manifest"]["warnings"][0]["path"], "monitors");
    assert!(
        alternate["manifest"]["warnings"][0]["message"]
            .as_str()
            .unwrap()
            .contains("experimental.monitors")
    );

    let inline = validate(json!({"experimental":{"monitors":[first]}}));
    assert_eq!(
        inline["provides"]["monitors"],
        json!([{"name":"z-log","command":"touch monitor-ran"}])
    );
    assert!(!workspace.path("monitor-ran").exists());
}

#[test]
fn plugin_validate_checks_monitor_declarations_and_file_paths() {
    let workspace = Workspace::new();
    let manifest = workspace.path(".claude-plugin/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::create_dir(workspace.path("directory.json")).unwrap();
    let validate = |monitors: Value| {
        std::fs::write(
            &manifest,
            json!({
                "name":"fixture","description":"Monitor fixture","version":"1.0.0",
                "author":{"name":"Test"}, "experimental":{"monitors":monitors}
            })
            .to_string(),
        )
        .unwrap();
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .args(["plugin", "validate", ".", "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["provides"], Value::Null);
        report["manifest"]["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|error| {
                (
                    error["path"].as_str().unwrap().to_owned(),
                    error["message"].as_str().unwrap().to_owned(),
                )
            })
            .collect::<Vec<_>>()
    };
    let monitor = json!({"name":"repeat","description":"Example","command":"printf test"});
    assert_eq!(
        validate(json!([monitor, monitor])),
        vec![(
            "experimental.monitors".into(),
            "Monitor names must be unique within a plugin".into()
        )]
    );
    assert_eq!(
        validate(json!([{"name":"a","description":"Example","command":""}])),
        vec![(
            "experimental.monitors.0.command".into(),
            "Too small: expected string to have >=1 characters".into()
        )]
    );
    assert_eq!(
        validate(
            json!([{"name":"a","description":"Example","command":"true","when":"on-skill-invoke:"}])
        ),
        vec![(
            "experimental.monitors.0.when".into(),
            "on-skill-invoke: must specify a skill name".into()
        )]
    );
    assert_eq!(
        validate(json!(["./directory.json"])),
        vec![("experimental.monitors".into(), "Invalid input".into())]
    );
    assert_eq!(
        validate(json!("./directory.json")),
        vec![(
            "experimental.monitors".into(),
            "Path is a directory; monitors must point to a JSON file: ./directory.json".into()
        )]
    );
    assert_eq!(validate(json!("missing.txt")), vec![
        ("experimental.monitors".into(), "Invalid string: must start with \"./\"".into()),
        ("experimental.monitors".into(), "Invalid string: must end with \".json\"".into()),
        ("experimental.monitors".into(), "Path not found: missing.txt. The runtime loader will report this as a load failure.".into())
    ]);
}

#[test]
fn plugin_validate_omits_inventory_when_a_monitor_config_file_is_invalid() {
    let workspace = Workspace::new();
    let manifest = workspace.path(".claude-plugin/plugin.json");
    let monitor = workspace.path("monitors/monitors.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::create_dir_all(monitor.parent().unwrap()).unwrap();
    std::fs::write(
        manifest,
        r#"{"name":"fixture","description":"Monitor fixture","version":"1.0.0","author":{"name":"Test"}}"#,
    )
    .unwrap();
    for contents in [
        "{",
        "{}",
        r#"[{"name":"a","command":"true","description":"x"},{"name":"a","command":"true","description":"x"}]"#,
    ] {
        std::fs::write(&monitor, contents).unwrap();
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .args(["plugin", "validate", ".", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["provides"], Value::Null);
        assert_eq!(report["hosts"], Value::Null);
        assert_eq!(report["contents"], json!([]));
    }
}
