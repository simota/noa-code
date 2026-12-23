use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use noa_code_core::{Tool, ToolContext, ToolDisposition};
use noa_code_tools::hooks::with_shell_directory;
use noa_code_tools::{Bash, PermissionMode, ProtectedPaths};
use serde_json::json;

use super::monitor::MonitorLines;
use super::*;
use crate::background_tasks::CHILD_SHELL;
use crate::sdk_hooks::MainShell;

#[test]
fn monitor_delivers_complete_lines_and_flushes_the_final_fragment_once() {
    let mut lines = MonitorLines::default();
    let mut delivered = Vec::new();
    lines.push("first\r", |line| delivered.push(line.to_owned()));
    assert!(delivered.is_empty());
    lines.push("\nsecond\nlast", |line| delivered.push(line.to_owned()));
    assert_eq!(delivered, ["first", "second"]);
    lines.finish(|line| delivered.push(line.to_owned()));
    lines.finish(|line| delivered.push(line.to_owned()));
    assert_eq!(delivered, ["first", "second", "last"]);
}

#[test]
fn monitor_truncates_an_oversized_line_without_breaking_utf8_or_the_following_line() {
    let mut lines = MonitorLines::default();
    let mut delivered = Vec::new();
    lines.push(&"界".repeat(1000), |line| delivered.push(line.to_owned()));
    lines.push("suffix\nnext\n", |line| delivered.push(line.to_owned()));
    assert_eq!(delivered, [format!("{}…", "界".repeat(682)), "next".into()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn monitor_rejects_a_private_websocket_endpoint() {
    let tool = Monitor {
        bash: Bash::new(PermissionMode::Full, |_| true, ProtectedPaths::default()),
        tasks: Tasks::default(),
        max_ms: 600_000,
        proxy: ProxySettings::default(),
        policy: Default::default(),
    };
    let output = tool
        .run(
            json!({"ws":{"url":"ws://127.0.0.1:1"},"description":"Read a feed"}),
            &ToolContext {
                cwd: std::env::temp_dir(),
            },
        )
        .await;
    assert!(
        output.is_error && output.content.contains("non-public address"),
        "{}",
        output.content
    );
    assert!(!tool.tasks.has_running_tasks());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn monitor_worker_delivers_stdout_and_finishes_on_a_runtime_thread() {
    use crate::background_tasks::Event;

    let directory =
        std::env::temp_dir().join(crate::managed_sessions::random_session_id().unwrap());
    fs::create_dir(&directory).unwrap();
    let context = ToolContext {
        cwd: directory.canonicalize().unwrap(),
    };
    let tasks = Tasks::default();
    let tool = Monitor {
        bash: Bash::new(PermissionMode::Full, |_| true, ProtectedPaths::default()),
        tasks: tasks.clone(),
        max_ms: 600_000,
        proxy: ProxySettings::default(),
        policy: Default::default(),
    };
    let output = tool
        .run(
            json!({
                "command":"printf 'first\\nlast'; printf 'diagnostic-only\\n' >&2",
                "description":"Read fixture output",
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.content);
    tokio::time::timeout(Duration::from_secs(5), async {
        while tasks.has_running_tasks() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let events = tasks.events();
    let [
        Event::Started(started),
        Event::MonitorActivity,
        Event::Finished { sdk },
    ] = events.as_slice()
    else {
        panic!("monitor must start and complete");
    };
    let path = Path::new(started["output_file"].as_str().unwrap());
    assert_eq!(started["task_type"], "local_monitor");
    assert_eq!(sdk["status"], "completed");
    let notes = tasks.take_monitor_context();
    assert!(notes[0].contains("<event>first</event>"));
    assert!(notes[1].contains("<event>last</event>"));
    assert!(notes[2].contains("completed"));
    assert!(!notes.iter().any(|note| note.contains("diagnostic-only")));
    assert_eq!(fs::read_to_string(path).unwrap(), "first\nlast");
    fs::remove_file(path).unwrap();
    fs::remove_dir(directory).unwrap();
}

#[tokio::test]
async fn foreground_bash_reports_the_file_in_the_current_shell_directory() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let child = root.join("child");
    fs::create_dir(&child).unwrap();
    fs::write(root.join("view.txt"), "root contents\n").unwrap();
    fs::write(child.join("view.txt"), "child contents\n").unwrap();
    let directories = crate::settings::DirectorySettings::default();
    directories.change_shell_directory(&child);
    let shell = MainShell {
        directories,
        input: json!({}),
        sdk: None,
    };
    let tool = AgentBash {
        bash: Bash::new(PermissionMode::Full, |_| true, ProtectedPaths::default()),
        tasks: Tasks::default(),
        key: BackgroundKey::default(),
        limits: None,
        isolated_process: false,
    };
    let context = ToolContext { cwd: root };
    let (output, accessed) = with_shell_directory(
        Some(Arc::new(shell)),
        tool.run_with_file_access(json!({"command":"cat view.txt"}), &context),
    )
    .await;
    assert_eq!(output.content, "exit: 0\nchild contents\n");
    assert_eq!(accessed, Some(child.join("view.txt")));
}

#[tokio::test]
async fn background_key_returns_a_tool_result_before_the_same_bash_finishes() {
    let directory =
        std::env::temp_dir().join(crate::managed_sessions::random_session_id().unwrap());
    fs::create_dir(&directory).unwrap();
    let directory = directory.canonicalize().unwrap();
    fs::create_dir(directory.join("child")).unwrap();
    let directories = crate::settings::DirectorySettings::default();
    directories.change_shell_directory(&directory);
    let shell = MainShell {
        directories: directories.clone(),
        input: json!({}),
        sdk: None,
    };
    let key = BackgroundKey::default();
    let tasks = Tasks::default();
    let tool = AgentBash {
        bash: Bash::new(PermissionMode::Full, |_| true, ProtectedPaths::default()),
        tasks: tasks.clone(),
        key: key.clone(),
        limits: None,
        isolated_process: false,
    };
    let context = ToolContext {
        cwd: directory.clone(),
    };
    let work = tokio::spawn(async move {
        with_shell_directory(
            Some(Arc::new(shell)),
            tool.run(
                json!({"command":"echo x >> launches; echo ready; touch started; while [ ! -f release ]; do sleep .02; done; cd child; echo finished"}),
                &context,
            ),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !directory.join("started").is_file() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(key.request());
    let output = tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .unwrap()
        .unwrap();
    assert!(!key.active());
    assert!(!output.is_error);
    let ToolDisposition::Completed(Some(result)) = output.disposition else {
        panic!("background Bash must return task metadata");
    };
    let file = Path::new(result["outputFile"].as_str().unwrap());
    assert!(tasks.has_running_tasks());
    fs::write(directory.join("release"), "").unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), tasks.wait_for_report())
            .await
            .unwrap()
    );
    assert_eq!(fs::read_to_string(file).unwrap(), "ready\nfinished\n");
    assert_eq!(
        fs::read_to_string(directory.join("launches")).unwrap(),
        "x\n"
    );
    assert_eq!(
        directories.shell_directory().as_deref(),
        Some(directory.as_path())
    );
    fs::remove_file(file).unwrap();
    fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn detached_bash_is_stopped_when_its_foreground_subagent_finishes() {
    let directory =
        std::env::temp_dir().join(crate::managed_sessions::random_session_id().unwrap());
    fs::create_dir(&directory).unwrap();
    let context = ToolContext {
        cwd: directory.canonicalize().unwrap(),
    };
    let tasks = Tasks::default();
    let tool = AgentBash {
        bash: Bash::new(PermissionMode::Full, |_| true, ProtectedPaths::default()),
        tasks: tasks.clone(),
        key: BackgroundKey::default(),
        limits: None,
        isolated_process: false,
    };
    let scope = tasks.child_shell_scope("foreground-child", None);
    let result = CHILD_SHELL
        .scope(scope.owner(), async {
            tool.run(
                json!({"command":"echo started; touch started; while [ ! -f release ]; do sleep .02; done", "run_in_background":true}),
                &context,
            )
            .await
        })
        .await;
    let ToolDisposition::Completed(Some(result)) = result.disposition else {
        panic!("background Bash must return task metadata");
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while !directory.join("started").is_file() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let id = result["backgroundTaskId"].as_str().unwrap();
    assert!(tasks.has_child_shells("foreground-child"));
    scope.finish(true).await;
    assert!(!tasks.has_running_tasks());
    assert!(
        tasks
            .command(crate::background_tasks::Command::Show(id))
            .contains("stopped")
    );
    assert!(tasks.notifications().is_empty());
    fs::remove_file(result["outputFile"].as_str().unwrap()).unwrap();
    fs::remove_dir_all(directory).unwrap();
}
