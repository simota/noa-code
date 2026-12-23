use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[test]
fn hosted_marketplace_http_add_refresh_and_preserve_cache_on_failure() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/index", listener.local_addr().unwrap());
    let document = |name: &str, description: &str| {
        json!({"name":name,"owner":{"name":"Fixture"},"plugins":[],"description":description})
            .to_string()
    };
    let first = document("hosted", "original");
    let second = document("hosted", "updated");
    let wrong = document("changed-name", "wrong marketplace");
    let ok = |body: &str| {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    let answers = [
        ("/index", "HTTP/1.1 302 Found\r\nLocation: /initial\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()),
        ("/initial", ok(&first)),
        ("/index", ok(&second)),
        ("/index", ok(&wrong)),
        ("/index", "HTTP/1.1 200 OK\r\nContent-Length: 5242881\r\nConnection: close\r\n\r\n".to_owned()),
        ("/index", "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/private\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()),
    ];
    let server = std::thread::spawn(move || {
        for (route, response) in answers {
            let (mut socket, _) = listener.accept().unwrap();
            let mut head = BufReader::new(&socket);
            let mut first = String::new();
            head.read_line(&mut first).unwrap();
            assert_eq!(
                first.split_ascii_whitespace().take(2).collect::<Vec<_>>(),
                ["GET", route]
            );
            loop {
                let mut line = String::new();
                assert!(head.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
            }
            socket.write_all(response.as_bytes()).unwrap();
        }
    });
    let invoke = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .args(["plugin", "marketplace"])
            .args(args)
            .arg("--json")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let run = |args: &[&str]| {
        let output = invoke(args);
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let add = run(&["add", &url]);
    assert_eq!(add["marketplace"], "hosted");
    let list = run(&["list"]);
    assert_eq!(list[0]["source"], "url");
    assert_eq!(list[0]["url"], url);
    let stored = PathBuf::from(list[0]["installLocation"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(&stored).unwrap(), first);
    assert_eq!(run(&["update", "hosted"])["outcome"], "ok");
    assert_eq!(std::fs::read_to_string(&stored).unwrap(), second);
    for message in ["name changed", "exceeds 5 MiB", "Cross-origin"] {
        let output = invoke(&["update", "hosted"]);
        assert!(!output.status.success());
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            result["message"].as_str().unwrap().contains(message),
            "{result}"
        );
        assert_eq!(std::fs::read_to_string(&stored).unwrap(), second);
    }
    server.join().unwrap();
}

#[test]
fn hosted_marketplace_cache_supports_git_entries_and_rejects_relative_entries() {
    let workspace = Workspace::new();
    let origin = Workspace::new();
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let market = registry.join("marketplaces");
    let catalog = market.join("hosted.json");
    for directory in [
        &config,
        &market.join("relative"),
        &origin.path(".claude-plugin"),
    ] {
        std::fs::create_dir_all(directory).unwrap();
    }
    std::fs::write(
        origin.path(".claude-plugin/plugin.json"),
        r#"{"name":"demo","version":"1.0.0"}"#,
    )
    .unwrap();
    origin.init_git();
    origin.git(&["add", "."]);
    origin.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.test",
        "commit",
        "-qm",
        "Fixture",
    ]);
    let source = json!({"source":"url","url":"https://catalog.example.test/index.json"});
    std::fs::write(
        registry.join("known_marketplaces.json"),
        json!({"hosted":{"source":source,"installLocation":catalog}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"extraKnownMarketplaces":{"hosted":{"source":source}}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        &catalog,
        json!({
            "name":"hosted","owner":{"name":"Fixture"},
            "metadata":{"large":"x".repeat(3 * 1024 * 1024)},
            "plugins":[
                {"name":"external","source":{"source":"url","url":format!("file://{}",origin.0.display())}},
                {"name":"relative","source":"./relative"}
            ]
        }).to_string(),
    ).unwrap();
    let invoke = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("GIT_ALLOW_PROTOCOL", "file")
            .args(args)
            .arg("--json")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let run = |args: &[&str]| {
        let output = invoke(args);
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    assert_eq!(
        run(&["plugin", "install", "external@hosted"])["outcome"],
        "ok"
    );
    assert_eq!(
        run(&["plugin", "marketplace", "list"])[0]["url"],
        "https://catalog.example.test/index.json"
    );
    assert_eq!(run(&["plugin", "list"])[0]["version"], "1.0.0");
    let failure = invoke(&["plugin", "install", "relative@hosted"]);
    assert!(!failure.status.success(), "{:?}", text(&failure));
    let failure: Value = serde_json::from_slice(&failure.stdout).unwrap();
    assert!(failure["message"].as_str().unwrap().contains("relative"));
    assert_eq!(
        run(&["plugin", "marketplace", "remove", "hosted"])["outcome"],
        "ok"
    );
    assert!(!catalog.exists());
    assert!(market.join("relative").is_dir());
    assert!(origin.path(".claude-plugin/plugin.json").is_file());
}

#[test]
fn external_git_plugins_install_pinned_subdirectories_and_update_from_their_origin() {
    let workspace = Workspace::new();
    let origin = workspace.path("origin");
    let project = workspace.path("project");
    let registry = workspace.path("registry");
    let config = workspace.path("config");
    let catalog = workspace.path("catalog/.claude-plugin");
    let plugin = origin.join("tools/demo");
    for directory in [&project, &config, &catalog, &plugin.join(".claude-plugin")] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&origin)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q", "--initial-branch=main"]);
    std::fs::write(origin.join(".claude-plugin.json"), "Outside the plugin").unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"fixture-tools"}"#,
    )
    .unwrap();
    std::fs::create_dir(plugin.join("commands")).unwrap();
    std::fs::write(
        plugin.join("commands/default-command.md"),
        "Default command.",
    )
    .unwrap();
    let commit = |marker| {
        std::fs::write(plugin.join("release.txt"), marker).unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", marker]);
        git(&["rev-parse", "HEAD"])
    };
    let original = commit("first");
    let current = commit("second");
    let write_catalog = |sha: &str, command: &str, listing_version: Option<&str>| {
        let mut demo = json!({"name":"demo","source":{
            "source":"git-subdir","url":"example/repository","path":"./tools/demo/",
            "ref":"main","sha":sha
        },"commands":{command:{"content":"Command from the catalog."}}});
        if let Some(version) = listing_version {
            demo["version"] = json!(version);
        }
        std::fs::write(
            catalog.join("marketplace.json"),
            json!({
                "name":"external","owner":{"name":"Fixture"},"plugins":[
                    demo,
                    {"name":"root-gh","version":"1.2.3","source":{
                        "source":"github","repo":"example/repository","ref":"main"
                    }},
                    {"name":"root-url","source":{
                        "source":"url","url":format!("file://{}", origin.display())
                    }}
                ]
            })
            .to_string(),
        )
        .unwrap();
    };
    write_catalog(&original, "cached-entry", None);
    let invoke = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.file://{}.insteadOf", origin.display()),
            )
            .env_remove("CLAUDE_CODE_PLUGIN_PREFER_HTTPS")
            .env(
                "GIT_CONFIG_VALUE_0",
                "git@github.com:example/repository.git",
            )
            .env("GIT_ALLOW_PROTOCOL", "file")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let run = |args: &[&str]| {
        let output = invoke(args);
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    run(&[
        "plugin",
        "marketplace",
        "add",
        catalog.join("marketplace.json").to_str().unwrap(),
        "--json",
    ]);
    for id in ["demo@external", "root-gh", "root-url"] {
        assert_eq!(run(&["plugin", "install", id, "--json"])["outcome"], "ok");
    }
    let listing = || run(&["plugin", "list", "--json"]);
    let entry = |id: &str| {
        listing()
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap()
            .clone()
    };
    let demo = entry("demo@external");
    assert_eq!(demo["version"], format!("{}-6d2c0b8f", &original[..12]));
    let previous = PathBuf::from(demo["installPath"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(previous.join("release.txt")).unwrap(),
        "first"
    );
    assert!(!previous.join(".claude-plugin.json").exists());
    let details = invoke(&["plugin", "details", "demo@external"]);
    let (stdout, stderr) = text(&details);
    assert!(details.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Skills (2)  cached-entry, default-command"),
        "{stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(previous.join(".claude-plugin/plugin.json")).unwrap(),
        r#"{"name":"fixture-tools"}"#
    );
    assert_eq!(entry("root-gh@external")["version"], "1.2.3");
    assert_eq!(entry("root-url@external")["version"], &current[..12]);

    write_catalog(&original, "updated-entry", Some("7.0.0"));
    let details = invoke(&["plugin", "details", "demo@external"]);
    let (stdout, stderr) = text(&details);
    assert!(details.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.starts_with(&format!(
            "fixture-tools {}\n",
            demo["version"].as_str().unwrap()
        )),
        "{stdout}"
    );
    assert!(
        stdout.contains("Skills (2)  default-command, updated-entry"),
        "{stdout}"
    );
    assert_eq!(entry("demo@external"), demo);

    write_catalog(
        "0000000000000000000000000000000000000000",
        "updated-entry",
        None,
    );
    let outcome = invoke(&["plugin", "update", "demo@external", "--json"]);
    assert!(!outcome.status.success(), "{:?}", text(&outcome));
    assert_eq!(entry("demo@external"), demo);
    write_catalog(&current, "updated-entry", None);
    let update = run(&["plugin", "update", "demo@external", "--json"]);
    assert_eq!(update["version"], format!("{}-6d2c0b8f", &current[..12]));
    let latest = entry("demo@external");
    let latest = Path::new(latest["installPath"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(latest.join("release.txt")).unwrap(),
        "second"
    );
    assert_eq!(
        std::fs::read_to_string(previous.join("release.txt")).unwrap(),
        "first"
    );
}

#[test]
fn plugin_marketplace_sparse_preserves_checkout_on_update_and_shortcut_reuse() {
    let workspace = Workspace::new();
    let origin = Workspace::new();
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let project = workspace.path("project");
    std::fs::create_dir_all(&project).unwrap();
    let write = |file: &str, contents: &str| {
        let path = origin.path(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    };
    let commit = |message| {
        origin.git(&["add", "."]);
        origin.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "-qm",
            message,
        ]);
    };
    origin.init_git();
    write(
        ".claude-plugin/marketplace.json",
        r#"{"name":"sparse-example","owner":{"name":"Fixture"},"plugins":[{"name":"demo","source":"./plugins/demo"}]}"#,
    );
    write(
        "plugins/demo/.claude-plugin/plugin.json",
        r#"{"name":"demo","version":"1.0.0"}"#,
    );
    write("docs/manual.txt", "outside selected directories");
    commit("Initial catalog");
    let invoke = |args: &[&str], protocol: &str, expected| {
        let output = noa_code_command(None, None)
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CODE_PLUGIN_PREFER_HTTPS", "1")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.file://{}.insteadOf", origin.0.display()),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                "https://github.com/example/fixture.git",
            )
            .env("GIT_ALLOW_PROTOCOL", protocol)
            .arg("plugin")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{args:?} {:?}",
            text(&output)
        );
        output
    };
    let recorded = || -> Value {
        serde_json::from_slice(&std::fs::read(registry.join("known_marketplaces.json")).unwrap())
            .unwrap()
    };
    let origin_path = origin.0.to_str().unwrap();
    let invalid = invoke(
        &[
            "marketplace",
            "add",
            origin_path,
            "--sparse",
            "plugins/demo",
        ],
        "file",
        1,
    );
    assert!(invalid.stdout.is_empty());
    let invalid = invoke(
        &[
            "marketplace",
            "add",
            "example/fixture",
            "--sparse",
            "../escape",
        ],
        "",
        1,
    );
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("Invalid Git marketplace sparse path")
    );
    assert!(!registry.join("known_marketplaces.json").exists());
    let args = [
        "marketplace",
        "add",
        "example/fixture",
        "--sparse",
        ".claude-plugin",
        "plugins/demo",
    ];
    invoke(&args, "file", 0);
    invoke(&args, "", 0);
    let original = recorded();
    let source = &original["sparse-example"]["source"];
    assert_eq!(
        source["sparsePaths"],
        json!([".claude-plugin", "plugins/demo"])
    );
    let initial = Path::new(
        original["sparse-example"]["installLocation"]
            .as_str()
            .unwrap(),
    );
    assert!(initial.join(".claude-plugin/marketplace.json").is_file());
    assert!(
        initial
            .join("plugins/demo/.claude-plugin/plugin.json")
            .is_file()
    );
    assert!(!initial.join("docs/manual.txt").exists());
    invoke(
        &[
            "install",
            "demo",
            "--marketplace",
            "https://github.com/example/fixture",
        ],
        "",
        0,
    );
    assert_eq!(recorded(), original);

    write(
        "plugins/demo/.claude-plugin/plugin.json",
        r#"{"name":"demo","version":"2.0.0"}"#,
    );
    commit("Update selected plugin");
    invoke(&["marketplace", "update", "sparse-example"], "file", 0);
    let refreshed = recorded();
    assert_eq!(&refreshed["sparse-example"]["source"], source);
    let current = Path::new(
        refreshed["sparse-example"]["installLocation"]
            .as_str()
            .unwrap(),
    );
    assert_ne!(current, initial);
    assert!(
        std::fs::read_to_string(current.join("plugins/demo/.claude-plugin/plugin.json"))
            .unwrap()
            .contains("2.0.0")
    );
    assert!(!current.join("docs/manual.txt").exists());
}
