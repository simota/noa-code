use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Stdio;

#[test]
fn local_plugin_zip_loads_for_one_session_and_preserves_script_permissions() {
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    let workspace = Workspace::new();
    let config = Workspace::new();
    let write_plugin = |file, prefix, name| {
        let mut archive = ZipWriter::new(std::fs::File::create(workspace.path(file)).unwrap());
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let manifest = json!({"name":name,"hooks":{
            "UserPromptSubmit":[{"hooks":[{
                "type":"command","command":"\"${CLAUDE_PLUGIN_ROOT}/guard.sh\""
            }]}],
            "SessionEnd":[{"hooks":[{
                "type":"command","command":"\"${CLAUDE_PLUGIN_ROOT}/guard.sh\" end"
            }]}],
        }});
        archive
            .start_file(format!("{prefix}.claude-plugin/plugin.json"), options)
            .unwrap();
        archive.write_all(manifest.to_string().as_bytes()).unwrap();
        archive
            .start_file(format!("{prefix}guard.sh"), options.unix_permissions(0o755))
            .unwrap();
        writeln!(archive, "#!/bin/sh\nif [ \"$1\" = end ]; then touch {name}-ended; exit 0; fi\nprintf '%s' \"$CLAUDE_PLUGIN_ROOT\" > {name}-root\necho {name}-guarded >&2\nexit 2").unwrap();
        archive.finish().unwrap();
    };
    write_plugin("first.zip", "", "first");
    write_plugin("second.ZIP", "distribution/", "second");
    std::fs::write(workspace.path("broken.zip"), "Invalid archive").unwrap();

    let launch = |extra: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", &config.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .args(["-p", "--no-session-persistence", "--output-format", "json"])
            .args(extra)
            .args(["--", "Run the archive fixtures."])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let loaded = launch(&[
        "--plugin-dir",
        "broken.zip",
        "--plugin-dir",
        "first.zip",
        "--plugin-dir",
        "second.ZIP",
    ]);
    let (out, err) = text(&loaded);
    assert!(loaded.status.success(), "{err}");
    let result: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(result["num_turns"], 0);
    assert!(workspace.path("first-ended").exists());
    assert!(workspace.path("second-ended").exists());
    assert!(
        err.contains("Cannot load local plugin: broken.zip"),
        "{err}"
    );
    for file in ["first-root", "second-root"] {
        let marker = workspace.path(file);
        let extracted = PathBuf::from(std::fs::read_to_string(&marker).unwrap());
        assert!(extracted.is_absolute());
        assert!(
            !extracted.exists(),
            "temporary plugin remained at {extracted:?}"
        );
        std::fs::remove_file(marker).unwrap();
    }
    let clean = launch(&[
        "--settings",
        r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"echo no-session-plugins >&2; exit 2"}]}]}}"#,
    ]);
    assert!(clean.status.success(), "{}", text(&clean).1);
    assert!(text(&clean).0.contains("no-session-plugins"));
    assert!(!workspace.path("first-root").exists());
    assert!(!workspace.path("second-root").exists());
}

#[test]
fn downloaded_plugin_zips_load_for_one_session_and_skip_failed_urls() {
    use zip::{ZipWriter, write::SimpleFileOptions};

    let workspace = Workspace::new();
    let config = Workspace::new();
    let plugin = |name: &str| {
        let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        zip.start_file(".claude-plugin/plugin.json", options)
            .unwrap();
        let manifest = json!({"name":name,"hooks":{
            "UserPromptSubmit":[{"hooks":[{
                "type":"command","command":format!("printf '%s' \"$CLAUDE_PLUGIN_ROOT\" > {name}-root; exit 2")
            }]}],
            "SessionEnd":[{"hooks":[{
                "type":"command","command":format!("test -d \"$CLAUDE_PLUGIN_ROOT\" && touch {name}-ended")
            }]}],
        }});
        zip.write_all(manifest.to_string().as_bytes()).unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        )
        .into_bytes();
        response.extend(bytes);
        response
    };
    let responses = [
        (
            "/start?signature=fixture-private",
            b"HTTP/1.1 302 Found\r\nLocation: /first\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        ),
        ("/first", plugin("first")),
        (
            "/missing?signature=fixture-private",
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        ),
        (
            "/large",
            b"HTTP/1.1 200 OK\r\nContent-Length: 134217729\r\nConnection: close\r\n\r\n".to_vec(),
        ),
        ("/last.zip", plugin("last")),
        ("/inventory", plugin("inventory")),
    ];
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (route, response) in responses {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = BufReader::new(&socket);
            let mut line = String::new();
            request.read_line(&mut line).unwrap();
            assert_eq!(
                line.split_whitespace().take(2).collect::<Vec<_>>(),
                ["GET", route]
            );
            loop {
                line.clear();
                assert!(request.read_line(&mut line).unwrap() > 0);
                let header = line.to_ascii_lowercase();
                assert!(!header.starts_with("referer:"));
                assert!(!header.starts_with("authorization:"));
                assert!(!header.starts_with("x-api-key:"));
                if line == "\r\n" {
                    break;
                }
            }
            socket.write_all(&response).unwrap();
        }
    });
    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", &config.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let urls =
        format!("{base}/start?signature=fixture-private {base}/missing?signature=fixture-private");
    let loaded = run(&[
        "-p",
        "--no-session-persistence",
        "--output-format",
        "json",
        "--plugin-url",
        &urls,
        "--plugin-url",
        &format!("{base}/large"),
        "--plugin-url",
        &format!("{base}/last.zip"),
        "--",
        "Run the archive fixtures.",
    ]);
    let (out, err) = text(&loaded);
    assert!(loaded.status.success(), "{out}\n{err}");
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["num_turns"], 0);
    assert!(
        err.contains("Cannot load plugin URL #2: The plugin ZIP server returned 404"),
        "{err}"
    );
    assert!(
        err.contains("Cannot load plugin URL #3: Plugin ZIP exceeds 128 MiB"),
        "{err}"
    );
    assert!(!err.contains("fixture-private"), "{err}");
    for name in ["first", "last"] {
        assert!(workspace.path(&format!("{name}-ended")).exists(), "{name}");
        let marker = workspace.path(&format!("{name}-root"));
        let extracted = PathBuf::from(std::fs::read_to_string(marker).unwrap());
        assert!(extracted.is_absolute());
        assert!(
            !extracted.exists(),
            "temporary plugin remained at {extracted:?}"
        );
    }
    let list = run(&[
        "--plugin-url",
        &format!("{base}/inventory"),
        "plugin",
        "list",
        "--json",
    ]);
    assert!(list.status.success(), "{:?}", text(&list));
    let plugins: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(plugins[0]["id"], "inventory@inline");
    assert_eq!(plugins[0]["scope"], "session");
    assert!(!std::path::Path::new(plugins[0]["installPath"].as_str().unwrap()).exists());
    assert!(!workspace.path("inventory-ended").exists());
    let next = run(&["plugin", "list", "--json"]);
    assert!(next.status.success(), "{:?}", text(&next));
    assert_eq!(
        serde_json::from_slice::<Value>(&next.stdout).unwrap(),
        json!([])
    );
    server.join().unwrap();
}

#[test]
fn local_plugin_hooks_merge_and_respect_disable_settings() {
    let workspace = Workspace::new();
    let plugin = workspace.path("plugin with spaces");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(plugin.join("hooks")).unwrap();
    let default = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/check.sh","default"]
    }]}]}});
    let mut manifest = json!({"name":"extras","hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/check.sh","manifest"]
    }]}]}});
    std::fs::write(plugin.join("hooks/hooks.json"), default.to_string()).unwrap();
    std::fs::write(plugin.join("check.sh"),
        "test \"$0\" = \"$CLAUDE_PLUGIN_ROOT/check.sh\" || exit 1\nprintf '%s\\n' \"$1\" >> plugin-events\n"
    ).unwrap();
    for (default_enabled, extra, expected) in [
        (true, json!({}), &["default", "manifest"][..]),
        (true, json!({"enabledPlugins":{"extras@inline":false}}), &[]),
        (true, json!({"disableAllHooks":true}), &[]),
        (false, json!({}), &[]),
        (
            false,
            json!({"enabledPlugins":{"extras@inline":true}}),
            &["default", "manifest"],
        ),
    ] {
        manifest["defaultEnabled"] = json!(default_enabled);
        std::fs::write(
            plugin.join(".claude-plugin/plugin.json"),
            manifest.to_string(),
        )
        .unwrap();
        let mark = workspace.path("plugin-events");
        std::fs::write(&mark, "").unwrap();
        let mut settings = extra;
        settings["hooks"] = json!({"UserPromptSubmit":[{"hooks":[{
            "type":"command","command":"exit 0"
        }]}]});
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "-p",
                "--no-session-persistence",
                "--plugin-dir",
                plugin.to_str().unwrap(),
                "--settings",
                &settings.to_string(),
                "Check the plugin.",
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success(), "{:?}", text(&output));
        let recorded = std::fs::read_to_string(&mark).unwrap();
        let mut events: Vec<_> = recorded.lines().collect();
        events.sort_unstable();
        assert_eq!(events, expected);
    }
}
