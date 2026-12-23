use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use noa_code_core::ToolContext;
use serde_json::json;

use super::*;

#[tokio::test]
async fn concurrent_once_hook_invocations_share_the_first_success() {
    let once = HookOnce::default();
    let invocations = std::sync::atomic::AtomicUsize::new(0);
    let run = || {
        HookOnce::run(
            Some(&once),
            async {
                let count = invocations.fetch_add(1, Ordering::Relaxed);
                tokio::task::yield_now().await;
                count > 0
            },
            |success| *success,
        )
    };
    let (first, second, third) = tokio::join!(run(), run(), run());
    assert_eq!(first, Some(false));
    assert_eq!(second, Some(true));
    assert_eq!(third, None);
    assert!(once.completed());
    assert_eq!(invocations.load(Ordering::Relaxed), 2);
}
use crate::{PermissionMode, PermissionRules, ProtectedPaths, default_tools_with_permissions};

#[test]
fn model_switch_command_hooks_default_to_thirty_seconds() {
    assert_eq!(
        command_event_timeout("PreModelSwitch"),
        Duration::from_secs(30)
    );
    assert_eq!(
        command_event_timeout("PostModelSwitch"),
        Duration::from_secs(30)
    );
}

#[tokio::test]
async fn plugin_hook_options_are_literal_arguments_and_environment_values() {
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path();
    let value = "${NOA_UNSET} $(touch expanded)";
    let options = Arc::new(BTreeMap::from([("target".into(), value.to_owned())]));
    let hook: CommandHook = serde_json::from_value(json!({
        "command":"/bin/sh",
        "args":["-c", "printf '%s\\n' \"$1\" \"$CLAUDE_PLUGIN_OPTION_TARGET\" > received", "fixture", "${user_config.target}"]
    })).unwrap();
    hook.with_plugin_options(path, path, options.clone())
        .run(path, b"{}")
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(path.join("received")).unwrap(),
        format!("{value}\n{value}\n")
    );
    assert!(!path.join("expanded").exists());
    let shell: CommandHook = serde_json::from_value(json!({
        "command":"touch unexpected; printf '%s' ${user_config.target}"
    }))
    .unwrap();
    let error = shell
        .with_plugin_options(path, path, options)
        .run(path, b"{}")
        .await
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(!path.join("unexpected").exists());
}

#[tokio::test]
async fn bound_peer_socket_is_visible_to_session_start_hooks_and_bash() {
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().join("peer socket");
    let rules = Arc::new(PermissionRules::default());
    let environment = rules.shell_environment().peer_socket();
    let socket = Arc::new(PeerSocket::new(path.clone(), "socket-fixture-token".into()));
    assert!(socket.matches_token("socket-fixture-token"));
    assert!(!format!("{socket:?}").contains("socket-fixture-token"));
    let hook = CommandHook::from_config(&json!({
        "type": "command",
        "command": r#"test -n "$CLAUDE_CODE_MESSAGING_TOKEN" && printf '%s' "$CLAUDE_CODE_MESSAGING_SOCKET""#,
    }))
    .unwrap()
    .with_peer_socket(environment.clone());
    environment.bind(socket);
    let output = hook
        .session_start(workspace.path(), b"{}", None)
        .await
        .unwrap();
    assert_eq!(
        output["hookSpecificOutput"]["additionalContext"].as_str(),
        path.to_str()
    );

    let tools = default_tools_with_permissions(
        PermissionMode::Full,
        |_| false,
        ProtectedPaths::default(),
        rules,
    );
    let bash = tools
        .iter()
        .find(|tool| tool.spec().name == "bash")
        .unwrap();
    let output = bash
        .run(
            json!({"command":r#"test -n "$CLAUDE_CODE_MESSAGING_TOKEN" && printf '%s' "$CLAUDE_CODE_MESSAGING_SOCKET""#}),
            &ToolContext { cwd: workspace.path().to_owned() },
        )
        .await;
    assert_eq!(output.content, format!("exit: 0\n{}", path.display()));
}

#[tokio::test]
async fn bash_sources_start_hook_files_in_configuration_order() {
    let workspace = tempfile::tempdir().unwrap();
    let rules = Arc::new(PermissionRules::default());
    let environment = rules.shell_environment();
    let base = workspace.path().join("base-script");
    std::fs::write(&base, "export NOA_ENV_FIXTURE=base").unwrap();
    environment.load_base(&base).unwrap();
    let definitions = json!([{"hooks": [
        {"type":"command", "command": r#"printf '%s' 'export NOA_ENV_FIXTURE="$NOA_ENV_FIXTURE:first"' >> "$CLAUDE_ENV_FILE""#},
        {"type":"command", "command": r#"printf '%s' 'export NOA_ENV_FIXTURE="$NOA_ENV_FIXTURE:second"' >> "$CLAUDE_ENV_FILE""#}
    ]}]);
    let commands: Vec<_> = CommandHook::matching(&definitions, "startup").collect();
    let first = commands[0]
        .environment_file(environment, ShellEnvironmentScope::Session)
        .unwrap()
        .unwrap();
    let second = commands[1]
        .environment_file(environment, ShellEnvironmentScope::Session)
        .unwrap()
        .unwrap();
    let first_path = first.file.path().to_owned();
    let second_path = second.file.path().to_owned();
    assert_ne!(first_path, second_path);
    commands[1]
        .session_start(workspace.path(), b"{}", Some(second))
        .await
        .unwrap();
    commands[0]
        .session_start(workspace.path(), b"{}", Some(first))
        .await
        .unwrap();
    assert!(!first_path.exists());
    assert!(!second_path.exists());
    let tools = default_tools_with_permissions(
        PermissionMode::Full,
        |_| false,
        ProtectedPaths::default(),
        rules.clone(),
    );
    let bash = tools
        .iter()
        .find(|tool| tool.spec().name == "bash")
        .unwrap();
    let result = bash
        .run(
            json!({"command":r#"printf '%s:%s' "$NOA_ENV_FIXTURE" "$(cat)""#}),
            &ToolContext {
                cwd: workspace.path().to_owned(),
            },
        )
        .await;
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(result.content, "exit: 0\nbase:first:second:");
}

#[tokio::test]
async fn a_hook_from_the_previous_session_cannot_add_to_the_new_shell_environment() {
    let workspace = tempfile::tempdir().unwrap();
    let environment = ShellEnvironment::default();
    let definitions = json!([{"hooks": [
        {"type":"command", "command":r#"printf '%s' 'export NOA_ENV_FIXTURE=old' > "$CLAUDE_ENV_FILE""#}
    ]}]);
    let command = CommandHook::matching(&definitions, "startup")
        .next()
        .unwrap();
    let before_clear = command
        .environment_file(&environment, ShellEnvironmentScope::Session)
        .unwrap();
    environment.reset();
    command
        .session_start(workspace.path(), b"{}", before_clear)
        .await
        .unwrap();
    assert!(environment.startup().0.is_empty());
}

#[tokio::test]
async fn changing_directory_keeps_session_scripts_and_retires_directory_scripts() {
    let workspace = tempfile::tempdir().unwrap();
    let environment = ShellEnvironment::default();
    let group = json!({"hooks":[{"type":"command","command":r#"cat > "$CLAUDE_ENV_FILE""#}]});
    let command = CommandHook::configured(&group).next().unwrap();
    let session = command
        .environment_file(&environment, ShellEnvironmentScope::Session)
        .unwrap();
    let old_directory = command
        .environment_file(&environment, ShellEnvironmentScope::Directory)
        .unwrap();
    let late_directory = command
        .environment_file(&environment, ShellEnvironmentScope::Directory)
        .unwrap();
    command
        .session_start(workspace.path(), b"export KEEP=1", session)
        .await
        .unwrap();
    command
        .directory_event(workspace.path(), b"export OLD=1", old_directory)
        .await
        .unwrap();
    environment.change_directory();
    command
        .directory_event(workspace.path(), b"export LATE=1", late_directory)
        .await
        .unwrap();
    assert_eq!(environment.startup().0, b"export KEEP=1\n");
}

#[tokio::test]
async fn matching_command_hooks_read_json_and_return_the_system_message() {
    let workspace = tempfile::tempdir().unwrap();
    let definitions = json!([
        {"matcher": "register_repo_root", "hooks": [{"type":"command","command":"exit 1"}]},
        {"matcher": "^slash_.*$", "hooks": [{"type":"command","command":"cat"}]},
        {"matcher": "slash_command", "hooks": [{"type":"command","if":"Write","command":"exit 2"}]},
    ]);
    let commands = CommandHook::matching(&definitions, "slash_command").collect::<Vec<_>>();
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0]
            .run(
                workspace.path(),
                br#"{"systemMessage":"next turn","continue":false}"#
            )
            .await
            .unwrap()
            .as_deref(),
        Some("next turn")
    );
}

#[tokio::test]
async fn exec_form_keeps_project_paths_and_arguments_literal() {
    let workspace = tempfile::tempdir().unwrap();
    let file = workspace.path().join("name 'with spaces'");
    std::fs::write(
        file,
        br#"{"systemMessage":"read without shell tokenization"}"#,
    )
    .unwrap();
    let definitions = json!([
        {"hooks": [{"type":"command","command":"cat","args":["${CLAUDE_PROJECT_DIR}/name 'with spaces'"]}]},
    ]);
    let command = CommandHook::matching(&definitions, "slash_command")
        .next()
        .unwrap();
    assert_eq!(
        command
            .run(workspace.path(), b"{}")
            .await
            .unwrap()
            .as_deref(),
        Some("read without shell tokenization")
    );
}

#[tokio::test]
async fn task_hook_exit_two_turns_stderr_into_a_block_reason() {
    let workspace = tempfile::tempdir().unwrap();
    let group = json!({"hooks":[{"type":"command","command":"printf 'Wrong stream'; printf 'Tests must pass\\n' >&2; exit 2"}]});
    let command = CommandHook::configured(&group).next().unwrap();
    assert_eq!(
        command.task_event(workspace.path(), b"{}").await.unwrap(),
        json!({"decision":"block","reason":"Tests must pass"})
    );
}

#[tokio::test]
async fn rewake_uses_exit_two_output_and_enforces_its_timeout() {
    let directory = tempfile::tempdir().unwrap();
    let run = async |command| {
        let hook = CommandHook::from_config(&serde_json::json!({
            "type":"command", "command":command, "async":true, "asyncRewake":true,
        }))
        .unwrap();
        assert!(hook.async_rewake());
        assert!(!hook.background());
        hook.run_async(directory.path(), b"{}", Duration::from_millis(400), None)
            .await
    };
    assert_eq!(
        run("printf stdout; printf stderr >&2; exit 2")
            .await
            .unwrap(),
        Some(AsyncCommandOutput::Rewake("stderr".into()))
    );
    assert_eq!(
        run("printf stdout; exit 2").await.unwrap(),
        Some(AsyncCommandOutput::Rewake("stdout".into()))
    );
    assert_eq!(
        run("printf ignored >&2; exit 0").await.unwrap(),
        Some(AsyncCommandOutput::Context(Vec::new()))
    );
    assert_eq!(
        run("printf ignored >&2; exit 1").await.unwrap(),
        Some(AsyncCommandOutput::Context(Vec::new()))
    );
    assert_eq!(
        run("sleep 5; exit 2").await.unwrap_err().kind(),
        ErrorKind::TimedOut
    );
}

#[tokio::test]
async fn a_command_hook_that_overruns_its_timeout_fails() {
    let workspace = tempfile::tempdir().unwrap();
    let definitions = json!([
        {"hooks": [{"type":"command","command":"sleep 10","timeout":1}]},
    ]);
    let command = CommandHook::matching(&definitions, "slash_command")
        .next()
        .unwrap();
    assert_eq!(
        command
            .run(workspace.path(), b"{}")
            .await
            .unwrap_err()
            .kind(),
        ErrorKind::TimedOut
    );
}

#[tokio::test]
async fn command_hook_receives_session_id_and_claude_pid() {
    let workspace = tempfile::tempdir().unwrap();
    let out = workspace.path().join("hook-env.txt");
    let definitions = json!([
        {"hooks": [{"type":"command","command": format!("printf '%s|%s' \"$CLAUDE_CODE_SESSION_ID\" \"$CLAUDE_PID\" > \"{}\"", out.display())}]},
    ]);
    let command = CommandHook::matching(&definitions, "slash_command")
        .next()
        .unwrap();
    command
        .run(workspace.path(), br#"{"session_id":"hook-sess-42"}"#)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        format!("hook-sess-42|{}", std::process::id())
    );
}
