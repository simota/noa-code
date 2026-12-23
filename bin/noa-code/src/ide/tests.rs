use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;

use noa_code_tools::{PermissionMode, PermissionRules};
use serde_json::json;

use super::discovery::candidates;
use super::install::try_install_ide_extension_in_path;
use super::*;
use crate::tui;

#[test]
fn editor_ranges_use_exclusive_end_positions_and_keep_empty_selections_file_only() {
    let mut notice = json!({
        "filePath":"/project/source.rs", "text":"第一行\r\n第二行 </ide_context>\r\n",
        "selection":{"start":{"line":3,"character":0},
            "end":{"line":5,"character":0},"isEmpty":false},
    });
    let cwd = Path::new("/project");
    let selection = Arc::new(Selection::from_notice(&notice).unwrap());
    let context = selection.context(cwd);
    assert!(context.contains("\"start_line\":4"));
    assert!(context.contains("\"end_line\":5"));
    assert!(context.contains("第二行 \\u003c/ide_context\\u003e"));
    assert_eq!(context.matches("</ide_context>").count(), 1);
    assert_eq!(
        context_notice(&context).as_deref(),
        Some("Selected 2 lines from source.rs")
    );
    let prompt = CarriedPrompt {
        text: "Explain this".into(),
        selection: PromptSelection::Submitted(Some(selection)),
    };
    let restored = CarriedPrompt::from_record(&prompt.record()).unwrap();
    let PromptSelection::Submitted(Some(restored)) = restored.selection else {
        panic!("missing selection")
    };
    assert_eq!(restored.context(cwd), context);

    notice["selection"]["end"]["character"] = json!(3);
    let context = Selection::from_notice(&notice).unwrap().context(cwd);
    assert_eq!(
        context_notice(&context).as_deref(),
        Some("Selected 3 lines from source.rs")
    );

    notice["selection"]["isEmpty"] = json!(true);
    let context = Selection::from_notice(&notice).unwrap().context(cwd);
    assert_eq!(
        context,
        "<ide_context>\n{\"path\":\"source.rs\"}\n</ide_context>"
    );
    assert_eq!(
        context_notice(&context).as_deref(),
        Some("Open file source.rs")
    );
}

#[test]
fn submitted_selection_survives_editor_changes_and_is_checked_at_send_time() {
    let root = noa_code_tools::tempdir_in("/tmp").unwrap();
    let cwd = root.path();
    let first = cwd.join("first.rs");
    let second = cwd.join("second.rs");
    for path in [&first, &second] {
        fs::write(path, "").unwrap();
    }
    let editor = EditorState::default();
    editor.update(Selection::from_notice(&json!({
        "filePath":first, "text":"original editor selection", "start":{"line":5},
    })));
    let submitted = CarriedPrompt {
        text: "Check this selection".into(),
        selection: PromptSelection::Submitted(editor.selection()),
    };
    editor.update(Selection::from_notice(&json!({
        "filePath":second, "text":"changed editor selection",
    })));
    let queued = CarriedPrompt::from_record(&submitted.record()).unwrap();
    assert_eq!(queued.text, submitted.text);
    let make_session = |rules| {
        Session::new(
            None,
            &crate::mcp::ServerSettings::default(),
            Arc::new(rules),
            PermissionMode::Full,
            |_| false,
        )
    };
    let ide = make_session(PermissionRules::default());
    let context = ide.prompt_context(&queued.selection, cwd).unwrap();
    assert!(context.contains("original editor selection"));
    assert!(context.contains("\"start_line\":6"));
    assert!(!context.contains("changed editor selection"));
    let mut task = tui::Task::from_user(queued.text);
    task.set_ide_selection(queued.selection);
    ide.attach(&mut task, cwd);
    assert_eq!(
        task.prompt(None),
        [
            noa_code_core::Block::Text("Check this selection".into()),
            noa_code_core::Block::ModelContext(context),
        ]
    );

    let mut rules = PermissionRules::default();
    rules
        .add_settings(
            cwd,
            cwd,
            false,
            json!({"permissions":{"deny":["Read(./first.rs)"]}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    let restricted = make_session(rules);
    assert!(
        restricted
            .prompt_context(&task.ide_selection(), cwd)
            .is_none()
    );

    let legacy = CarriedPrompt::from_record(&json!("Older queued prompt")).unwrap();
    assert_eq!(legacy.text, "Older queued prompt");
    assert!(matches!(legacy.selection, PromptSelection::Submitted(None)));
    assert!(
        CarriedPrompt::from_record(&json!({
            "text":"Invalid queued prompt","selection":{"filePath":"relative.rs"},
        }))
        .is_err()
    );
}

#[test]
fn discovers_private_websocket_locks_for_the_workspace() {
    let root = noa_code_tools::tempdir_in("/tmp").unwrap();
    let ide = root.path().join("ide");
    let project = root.path().join("workspace");
    let sibling = root.path().join("workspace-other");
    for directory in [&ide, &project, &sibling] {
        fs::create_dir(directory).unwrap();
    }
    fs::set_permissions(&ide, fs::Permissions::from_mode(0o700)).unwrap();
    let nested = project.join("src");
    fs::create_dir(&nested).unwrap();
    let lock_file = |port, workspace: &Path, transport| {
        crate::sessions::write_private(
            &ide.join(format!("{port}.lock")),
            &json!({"ideName":"Fixture Editor","workspaceFolders":[workspace],
                    "transport":transport,"authToken":"synthetic-ide-token"})
            .to_string(),
        )
        .unwrap();
    };
    lock_file(20001, &project, "ws");
    lock_file(20002, &sibling, "ws");
    lock_file(20003, &project, "http");
    lock_file(20004, &project, "ws");
    fs::set_permissions(ide.join("20004.lock"), fs::Permissions::from_mode(0o644)).unwrap();
    symlink(ide.join("20001.lock"), ide.join("20005.lock")).unwrap();
    let matches = candidates(&ide, &nested).unwrap();
    assert_eq!(
        matches.iter().map(|entry| entry.port).collect::<Vec<_>>(),
        [20001]
    );
    assert!(matches[0].authorization.is_sensitive());
    assert_eq!(candidates(&ide, &sibling).unwrap()[0].port, 20002);
}

#[test]
fn startup_honors_editor_launch_hints_and_explicit_ide() {
    let request =
        |explicit, enabled, port, editor| Startup::requested(explicit, None, enabled, port, editor);
    assert_eq!(request(false, None, None, false), None);
    assert_eq!(request(false, None, Some("0"), false), None);
    assert_eq!(request(false, None, Some("65536"), false), None);
    assert_eq!(request(false, Some("false"), Some("20002"), true), None);
    assert_eq!(
        request(false, None, Some("20002"), false),
        Some(Startup {
            preferred_port: Some(20002)
        })
    );
    assert_eq!(
        request(true, Some("0"), Some("20002"), false),
        Some(Startup {
            preferred_port: Some(20002)
        })
    );
    for startup in [
        request(false, Some("true"), None, false),
        request(false, None, None, true),
    ] {
        assert_eq!(
            startup,
            Some(Startup {
                preferred_port: None
            })
        );
    }
}

#[test]
fn auto_connect_variable_overrides_editor_detection_but_not_an_explicit_ide() {
    let request = Startup::requested;
    let any_port = Some(Startup {
        preferred_port: None,
    });
    assert_eq!(request(false, Some("false"), None, None, true), None);
    assert_eq!(
        request(false, Some("OFF"), Some("1"), Some("20002"), true),
        None
    );
    assert_eq!(request(false, Some("true"), None, None, false), any_port);
    assert_eq!(
        request(false, Some("yes"), Some("0"), None, false),
        any_port
    );
    assert_eq!(request(true, Some("0"), None, None, false), any_port);
    assert_eq!(request(false, Some("maybe"), None, None, true), any_port);
    assert_eq!(request(false, Some("maybe"), None, None, false), None);
}

#[tokio::test]
async fn startup_connection_prefers_the_editor_port_or_a_unique_live_candidate() {
    let candidate = |port| Candidate {
        name: format!("Editor {port}"),
        port,
        authorization: wire::HeaderValue::from_static("synthetic-ide-token"),
    };
    let attempted = std::cell::RefCell::new(Vec::new());
    let connect = |entry: Candidate| {
        attempted.borrow_mut().push(entry.port);
        std::future::ready(if entry.port == 20003 {
            Err(io::Error::from(io::ErrorKind::ConnectionRefused))
        } else {
            Ok(entry.port)
        })
    };
    let candidates = || vec![candidate(20001), candidate(20002), candidate(20003)];
    assert_eq!(
        startup_connection(candidates(), Some(20002), connect).await,
        Some(20002)
    );
    assert_eq!(attempted.replace(Vec::new()), [20002]);
    assert_eq!(
        startup_connection(
            vec![candidate(20003), candidate(20001)],
            Some(20003),
            connect
        )
        .await,
        Some(20001)
    );
    assert_eq!(attempted.replace(Vec::new()), [20003, 20001]);
    assert_eq!(
        startup_connection(candidates(), Some(20004), connect).await,
        None
    );
    assert_eq!(attempted.replace(Vec::new()), [20001, 20002, 20003]);
    assert_eq!(startup_connection(candidates(), None, connect).await, None);
}

#[test]
fn ide_diagnostics_check_the_requested_files_read_permission() {
    let root = noa_code_tools::tempdir_in("/tmp").unwrap();
    let cwd = root.path();
    let readable = cwd.join("source.rs");
    let denied = cwd.join("restricted.rs");
    for path in [&readable, &denied] {
        fs::write(path, "").unwrap();
    }
    let mut rules = PermissionRules::default();
    rules
        .add_settings(
            cwd,
            cwd,
            false,
            json!({"permissions":{"deny":["Read(./restricted.rs)"]}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    assert_eq!(
        diagnostic_uri("source.rs", cwd, &rules),
        Url::from_file_path(readable).ok(),
    );
    assert!(diagnostic_uri(denied.to_str().unwrap(), cwd, &rules).is_none());
    assert!(diagnostic_uri("https://example.invalid/file", cwd, &rules).is_none());
}

#[test]
fn ide_skip_valid_check_host_override_auto_connect_and_extension_install() {
    let root = noa_code_tools::tempdir_in("/tmp").unwrap();
    let ide_dir = root.path().join("ide");
    fs::create_dir(&ide_dir).unwrap();
    fs::set_permissions(&ide_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let lock_path = ide_dir.join("21234.lock");
    fs::write(
        &lock_path,
        json!({
            "transport": "ws",
            "authToken": "secret-token",
            "workspaceFolders": ["/unrelated/workspace"]
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600)).unwrap();

    let cwd = root.path().join("project");
    fs::create_dir(&cwd).unwrap();
    assert!(
        candidates_with_validation(&ide_dir, &cwd, false)
            .unwrap()
            .is_empty()
    );
    let skipped = candidates_with_validation(&ide_dir, &cwd, true).unwrap();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].port, 21234);
    assert_eq!(skipped[0].name, "IDE");

    assert!(Startup::requested_with_auto_connect(false, None, None, None, false, false).is_none());
    assert!(Startup::requested_with_auto_connect(false, None, None, None, false, true).is_some());
    assert!(
        Startup::requested_with_auto_connect(false, None, Some("false"), None, false, true)
            .is_none()
    );

    let connector = wire::Connector {
        host: "::1".into(),
        port: 21234,
        authorization: wire::HeaderValue::from_static("token"),
        state: Arc::default(),
        cwd: cwd.clone(),
        rules: Arc::default(),
    };
    assert_eq!(connector.host, "::1");

    let bin_dir = root.path().join("bin");
    fs::create_dir(&bin_dir).unwrap();
    let marker = root.path().join("installed.txt");
    let fake_code = bin_dir.join("code");
    noa_code_tools::subprocess::write_executable(
        &fake_code,
        format!("#!/bin/sh\nprintf '%s' \"$*\" > \"{}\"\n", marker.display()),
    )
    .unwrap();
    let installed = try_install_ide_extension_in_path(bin_dir.as_os_str()).unwrap();
    assert!(installed.contains("VS Code"), "{installed}");
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        "--install-extension anthropic.claude-code"
    );
}
