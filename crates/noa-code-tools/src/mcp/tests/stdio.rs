use super::*;

#[tokio::test]
async fn stdio_allowlist_env_filters_shell_variables_and_keeps_baseline_and_configured_env() {
    let area = crate::tempdir().unwrap();
    let script = area.path().join("env-server.sh");
    std::fs::write(
            &script,
            r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"env","version":"1"}}}\n' "$id" ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"dump","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
    *'"method":"tools/call"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"pkg=%s|explicit=%s|path_nonempty=%s|claudecode=%s"}]}}\n' "$id" "${CARGO_PKG_NAME:-MISSING}" "${CUSTOM_SERVER_VAR:-MISSING}" "${PATH:+YES}" "${CLAUDECODE:-MISSING}" ;;
  esac
done
"#,
        )
        .unwrap();
    let run = |allowlist_env: bool| {
        let script = script.clone();
        let cwd = area.path().to_owned();
        async move {
            let config = StdioConfig {
                command: "sh".into(),
                args: vec![script.to_string_lossy().into_owned()],
                env: BTreeMap::from([("CUSTOM_SERVER_VAR".into(), "kept".into())]),
                allowlist_env,
            };
            let tools =
                Discovered::open("fixture", Box::new(config.in_directory(cwd.clone())), None)
                    .await
                    .unwrap()
                    .into_tools(&Arc::default(), PermissionMode::Full, |_| true);
            tools[0].run(json!({}), &ToolContext { cwd }).await.content
        }
    };
    let inherited = run(false).await;
    assert!(inherited.contains("pkg=noa-code-tools"), "{inherited}");
    assert!(inherited.contains("explicit=kept"), "{inherited}");

    let allowlisted = run(true).await;
    assert!(allowlisted.contains("pkg=MISSING"), "{allowlisted}");
    assert!(allowlisted.contains("explicit=kept"), "{allowlisted}");
    assert!(allowlisted.contains("path_nonempty=YES"), "{allowlisted}");
    assert!(allowlisted.contains("claudecode=1"), "{allowlisted}");
}

#[tokio::test]
async fn stdio_mcp_receives_claude_code_session_id() {
    let workspace = tempfile::tempdir().unwrap();
    let recorded = workspace.path().join("mcp-session-id.txt");
    let config = StdioConfig {
        command: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            format!(
                "printf '%s' \"$CLAUDE_CODE_SESSION_ID\" > \"{}\"; exit 0",
                recorded.display()
            ),
        ],
        env: BTreeMap::new(),
        allowlist_env: false,
    };
    let connector = config.in_directory_with_session(
        workspace.path().to_path_buf(),
        None,
        Some("mcp-sess-99".into()),
    );
    let mut transport = connector.open().await.unwrap();
    let _ = transport.receive().await;
    for _ in 0..50 {
        if let Ok(value) = std::fs::read_to_string(&recorded)
            && value == "mcp-sess-99"
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        std::fs::read_to_string(&recorded).unwrap_or_default(),
        "mcp-sess-99"
    );
}
