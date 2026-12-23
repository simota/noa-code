use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::io::Write;
use std::process::Stdio;

#[test]
fn sdk_parent_disables_workspace_and_plugin_hooks_but_keeps_the_sdk_callback() {
    for disabled in [false, true] {
        let workspace = Workspace::new();
        let config = workspace.path("config");
        let project = workspace.path(".claude");
        let plugin = workspace.path("fixture-plugin");
        for path in [
            &config,
            &project,
            &plugin.join(".claude-plugin"),
            &plugin.join("hooks"),
        ] {
            std::fs::create_dir_all(path).unwrap();
        }
        let hook = |marker| {
            json!({"hooks":{"UserPromptSubmit":[{"hooks":[
                {"type":"command","command":format!("touch {marker}")}
            ]}]}})
        };
        for (path, marker) in [
            (config.join("settings.json"), "user-marker"),
            (project.join("settings.json"), "project-marker"),
            (project.join("settings.local.json"), "local-marker"),
            (plugin.join("hooks/hooks.json"), "plugin-marker"),
        ] {
            std::fs::write(path, hook(marker).to_string()).unwrap();
        }
        std::fs::write(
            plugin.join(".claude-plugin/plugin.json"),
            r#"{"name":"fixture"}"#,
        )
        .unwrap();
        let parent = format!(
            "--managed-settings={}",
            json!({
                "disableAllHooks":disabled,
                "hooks":hook("untrusted-parent-marker")["hooks"]
            })
        );
        let flag = format!("--settings={}", hook("flag-marker"));
        let plugin = format!("--plugin-dir={}", plugin.display());
        let mut stream = PrintStream::offline(
            &workspace,
            &["--no-session-persistence", &parent, &flag, &plugin],
        );
        let init = stream.control(
            "init",
            json!({"subtype":"initialize", "hooks":{
                "UserPromptSubmit":[{"hookCallbackIds":["fixture"]}]
            }}),
        );
        assert_eq!(init["subtype"], "success");
        stream.send(
            json!({"type":"user","message":{"role":"user","content":"Synthetic hook fixture."}}),
        );
        let callback = stream.until("control_request");
        assert_eq!(callback["request"]["callback_id"], "fixture");
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":callback["request_id"],"response":{"continue":false}
        }}));
        stream.until("result");
        for marker in [
            "user-marker",
            "project-marker",
            "local-marker",
            "plugin-marker",
            "flag-marker",
        ] {
            assert_eq!(workspace.path(marker).is_file(), !disabled, "{marker}");
        }
        assert!(!workspace.path("untrusted-parent-marker").exists());
        stream.finish();
    }
}

#[test]
fn sdk_parent_sandbox_permission_applies_to_file_reads_and_shell_availability() {
    let workspace = Workspace::new();
    let denied = workspace.path("blocked.txt");
    let ordinary = workspace.path("ordinary.txt");
    for path in [&denied, &ordinary] {
        std::fs::write(path, "only fixture data").unwrap();
    }
    let policy = format!(
        "--managed-settings={}",
        json!({
            "sandbox":{"enabled":true, "filesystem":{"denyRead":["./blocked.txt"]}}
        })
    );
    let mut stream = PrintStream::offline(&workspace, &["--no-session-persistence", &policy]);
    assert_eq!(
        stream.control("initialize", json!({"subtype":"initialize"}))["subtype"],
        "success"
    );
    for (name, path, expected) in [
        ("blocked", denied, "error"),
        ("ordinary", ordinary, "success"),
    ] {
        let result = stream.control(name, json!({"subtype":"read_file","path":path}));
        assert_eq!(result["subtype"], expected, "{result}");
    }
    stream.send(json!({"type":"user","message":{"role":"user","content":"/context"}}));
    let init = stream.until("system");
    assert_eq!(init["subtype"], "init");
    let tools = init["tools"].as_array().unwrap();
    assert_eq!(tools.contains(&json!("Bash")), cfg!(target_os = "macos"));
    assert!(tools.contains(&json!("Read")));
    assert_eq!(stream.until("result")["is_error"], false);
    stream.finish();
}

#[test]
fn sdk_parent_managed_permissions_apply_before_the_first_control_response() {
    let workspace = Workspace::new();
    let outside = Workspace::new();
    std::fs::create_dir(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"permissions":{"deny":["Read(./personal.txt)"]}}"#,
    )
    .unwrap();
    let host = workspace.path("host.txt");
    let personal = workspace.path("personal.txt");
    let added = outside.path("added.txt");
    for path in [&host, &personal, &added] {
        std::fs::write(path, "fixture only").unwrap();
    }
    let policy = json!({
        "allowManagedPermissionRulesOnly": true,
        "outputStyle": "ignored",
        "permissions": {
            "deny": ["Read(/host.txt)"],
            "additionalDirectories": [outside.0],
            "defaultMode": "bypassPermissions"
        }
    });
    let inline = format!("--managed-settings={policy}");
    for flags in [
        vec![inline.as_str()],
        vec!["--await-initialize", "--managed-settings-in-initialize"],
        vec![],
    ] {
        let applied = !flags.is_empty();
        let mut init = json!({"subtype":"initialize"});
        if flags.len() != 1 {
            init["managedSettings"] = policy.clone();
        }
        let mut args = vec!["--no-session-persistence", "--setting-sources", "user"];
        args.extend(flags);
        let mut stream = PrintStream::offline(&workspace, &args);
        assert_eq!(stream.control("initialize", init)["subtype"], "success");
        let report = stream.control("settings", json!({"subtype":"get_settings"}));
        let policy_report = report["response"]["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|source| source["source"] == "policySettings");
        assert_eq!(policy_report.is_some(), applied);
        if let Some(policy_report) = policy_report {
            let settings = &policy_report["settings"];
            assert_eq!(settings["allowManagedPermissionRulesOnly"], true);
            assert_eq!(settings["permissions"]["deny"], json!(["Read([redacted])"]));
            assert!(settings["permissions"].get("defaultMode").is_none());
            assert!(settings.get("outputStyle").is_none());
        }
        for (name, path, admitted) in [
            ("host", &host, !applied),
            ("personal", &personal, applied),
            ("extra", &added, applied),
        ] {
            let read = stream.control(name, json!({"subtype":"read_file","path":path}));
            assert_eq!(read["subtype"] == "success", admitted, "{name}: {read}");
        }
        stream.finish();
    }
}

#[test]
fn sdk_parent_initialize_refuses_an_uninitialized_or_ambiguous_policy() {
    let workspace = Workspace::new();
    let flags = [
        "-p",
        "--input-format=stream-json",
        "--output-format=stream-json",
        "--verbose",
        "--await-initialize",
        "--managed-settings-in-initialize",
    ];
    for (additional, request, expected) in [
        (
            None,
            json!({"subtype":"read_file","path":"example.txt"}),
            "initialize control request as the first stdin line",
        ),
        (
            None,
            json!({"subtype":"initialize","managedSettings":[]}),
            "initialize.managedSettings to be a JSON object",
        ),
        (
            Some("--managed-settings={}"),
            json!({"subtype":"initialize","managedSettings":{}}),
            "cannot be used with --managed-settings",
        ),
    ] {
        let mut args = flags.to_vec();
        args.extend(additional);
        let input = json!({"type":"control_request","request_id":"first","request":request});
        let mut command = noa_code_command(None, None);
        let mut child = command
            .current_dir(&workspace.0)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{input}").unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(!result.status.success());
        let (stdout, stderr) = text(&result);
        assert!(stdout.is_empty(), "{stdout}");
        assert!(stderr.contains(expected), "{stderr}");
    }
}
