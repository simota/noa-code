use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::workspace::Workspace;
use serde_json::Value;

#[test]
fn startup_files_are_saved_before_the_first_turn() {
    let workspace = Workspace::new();
    let binary = "fixture\0☃\n";
    let server = FakeAnthropic::serving(vec![
        format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{binary}",
            binary.len()
        ),
        "HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nnotes".into(),
        reply("ready", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CODE_SESSION_ACCESS_TOKEN", "test-session-token")
        .args([
            "-p",
            "Read my files",
            "--no-session-persistence",
            "--file",
            "file_one:assets/data.bin",
            "file_two:notes.txt",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(text(&output).0.contains("ready"));
    assert_eq!(
        std::fs::read(workspace.path("assets/data.bin")).unwrap(),
        binary.as_bytes()
    );
    assert_eq!(
        std::fs::read(workspace.path("notes.txt")).unwrap(),
        b"notes"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[..2].iter().all(Value::is_null));
    assert!(requests[2]["messages"].is_array());
}

#[test]
fn startup_files_leave_no_partial_file_after_a_truncated_response() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        "HTTP/1.1 200 OK\r\ncontent-length: 20\r\nconnection: close\r\n\r\nshort".into(),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CODE_SESSION_ACCESS_TOKEN", "test-session-token")
        .args([
            "-p",
            "Hello",
            "--no-session-persistence",
            "--file",
            "file_fixture:assets/file.bin",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(text(&output).1.contains("--file assets/file.bin"));
    assert!(!workspace.path("assets").exists());
    assert_eq!(std::fs::read_dir(&workspace.0).unwrap().count(), 0);
    assert_eq!(server.requests(), [Value::Null]);
}

#[test]
fn startup_files_fail_before_the_turn_on_a_missing_token_or_unsafe_destination() {
    let workspace = Workspace::new();
    let outside = Workspace::new();
    std::fs::write(workspace.path("existing.txt"), "keep").unwrap();
    std::os::unix::fs::symlink(&outside.0, workspace.path("link")).unwrap();
    for (spec, token, error) in [
        (
            "file_fixture:file.txt",
            None,
            "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
        ),
        (
            "file_fixture:../file.txt",
            Some("synthetic"),
            "relative path",
        ),
        ("file_fixture:link/file.txt", Some("synthetic"), "directory"),
        (
            "file_fixture:existing.txt",
            Some("synthetic"),
            "already exists",
        ),
    ] {
        let mut command = noa_code_command(None, None);
        command.env_remove("CLAUDE_CODE_SESSION_ACCESS_TOKEN");
        if let Some(token) = token {
            command.env("CLAUDE_CODE_SESSION_ACCESS_TOKEN", token);
        }
        let output = command
            .current_dir(&workspace.0)
            .args(["-p", "Hello", "--no-session-persistence", "--file", spec])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{spec}");
        assert!(
            text(&output).1.contains(error),
            "{spec}: {}",
            text(&output).1
        );
    }
    assert!(!outside.path("file.txt").exists());
    assert_eq!(
        std::fs::read_to_string(workspace.path("existing.txt")).unwrap(),
        "keep"
    );
}
