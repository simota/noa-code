use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn doctor_repair_requires_confirmation_in_the_terminal() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let file = config.join("settings.json");
    for (initial, action, reply) in [
        (
            r#"{"model":23,"autoMemoryEnabled":false}"#,
            "Remove the invalid model value",
            "no\n",
        ),
        (
            r#"{"model":23,"autoMemoryEnabled":false}"#,
            "Remove the invalid model value",
            "yes\n",
        ),
        (
            r#"{"autoMemoryEnabled":false,}"#,
            "Remove 1 trailing comma",
            "no\n",
        ),
        (
            r#"{"autoMemoryEnabled":false,}"#,
            "Remove 1 trailing comma",
            "yes\n",
        ),
    ] {
        std::fs::write(&file, initial).unwrap();
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &config)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("TERM", "dumb")
            .current_dir(&workspace.0);
        let output = terminal_sequence(
            command,
            &[
                "--auto-route",
                "--settings",
                r#"{"permissions":{"disableAutoMode":"disable"}}"#,
                "/doctor",
            ],
            &[("Type yes to approve: ", reply), ("noa-code> ", "/exit\n")],
        );
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(stderr.contains(action), "{stderr}");
        let written = std::fs::read_to_string(&file).unwrap();
        if reply == "yes\n" {
            assert_eq!(
                serde_json::from_str::<Value>(&written).unwrap(),
                json!({"autoMemoryEnabled":false})
            );
            if action.contains("comma") {
                assert_eq!(written, r#"{"autoMemoryEnabled":false}"#);
            }
        } else {
            assert_eq!(written, initial);
        }
        assert_eq!(stdout.contains("Applied:"), reply == "yes\n");
    }
}

#[test]
fn doctor_saves_auto_as_the_personal_default_for_future_sessions() {
    let workspace = Workspace::new();
    let user = workspace.path("personal");
    std::fs::create_dir(&user).unwrap();
    let file = user.join("settings.json");
    let original = json!({"permissions":{"defaultMode":"acceptEdits","deny":["Bash(rm *)"]},"autoMemoryEnabled":false});
    std::fs::write(&file, original.to_string()).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &user)
            .env("CLAUDE_CONFIG_DIR", &user)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("TERM", "dumb")
            .current_dir(&workspace.0);
        command
    };
    let args = ["--plain", "--auto-route", "/doctor"];
    let status = ("noa-code> ", "/permissions\n");
    let close = ("Choose an option or press Enter to close: ", "\n");
    let exit = ("noa-code> ", "/exit\n");
    for answer in ["no\n", "yes\n"] {
        let output = terminal_sequence_with_stdout(
            command(),
            &args,
            &[("Type yes to approve: ", answer), status, close, exit],
            true,
        );
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(
            stderr.contains("Set your default permission mode to auto"),
            "{stderr}"
        );
        assert!(stderr.contains("Permission mode  acceptEdits"), "{stderr}");
        let written: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let mut expected = original.clone();
        if answer == "yes\n" {
            expected["permissions"]["defaultMode"] = json!("auto");
        }
        assert_eq!(written, expected);
    }
    let output = terminal_sequence_with_stdout(command(), &args, &[status, close, exit], true);
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stderr.contains("Permission mode  auto"), "{stderr}");
    assert!(
        !stderr.contains("Set your default permission mode to auto"),
        "{stderr}"
    );
    let output = terminal_sequence_with_stdout(
        command(),
        &[
            "--plain",
            "--auto-route",
            "--permission-mode",
            "default",
            "/doctor",
        ],
        &[status, close, exit],
        true,
    );
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(text(&output).1.contains("Permission mode  default"));
}

#[test]
fn doctor_repairs_confirmed_duplicates_in_local_instructions() {
    use std::os::unix::fs::PermissionsExt;

    let workspace = Workspace::new();
    let user = workspace.path("config");
    std::fs::create_dir(&user).unwrap();
    let shared = workspace.path("CLAUDE.md");
    let local = workspace.path("CLAUDE.local.md");
    let guide = "Run the workspace checks.\n\n## Build\n\n- Verify generated files.\n- Retain the lockfile.\n\n## Release\n\nPublish from a clean tree.\n";
    let initial = "\u{feff}Run the workspace checks.\r\n\r\n## Build\r\n\r\n- Verify generated files.\r\n- Inspect local timing.\r\n\r\n## Experiments\r\n\r\nPublish from a clean tree.\r\n\r\n```md\r\nRun the workspace checks.\r\n```\r\n";
    let updated = "\u{feff}\r\n## Build\r\n\r\n- Inspect local timing.\r\n\r\n## Experiments\r\n\r\nPublish from a clean tree.\r\n\r\n```md\r\nRun the workspace checks.\r\n```\r\n";
    workspace.init_git();
    std::fs::write(&shared, guide).unwrap();
    std::fs::write(&local, initial).unwrap();
    std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o640)).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &user)
            .env("CLAUDE_CONFIG_DIR", &user)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("TERM", "dumb")
            .args([
                "--settings",
                r#"{"permissions":{"disableAutoMode":"disable"}}"#,
            ])
            .current_dir(&workspace.0);
        command
    };
    let report = |sources| {
        let output = command()
            .args([
                "-p",
                "--trust-project-instructions",
                "--setting-sources",
                sources,
                "/doctor",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        text(&output).0
    };
    assert!(report("project,local").contains("Repeated instruction blocks: 3"));
    let args = ["--auto-route", "--trust-project-instructions", "/doctor"];
    let exit = ("noa-code> ", "/exit\n");
    let diagnostic = terminal_sequence(command(), &args, &[exit]);
    assert!(diagnostic.status.success(), "{:?}", text(&diagnostic));
    assert!(!text(&diagnostic).1.contains("instruction repair"));

    workspace.git(&["add", "CLAUDE.md"]);
    workspace.git(&[
        "-c",
        "user.name=Noa Test",
        "-c",
        "user.email=noa@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "Add shared instructions",
    ]);
    for restriction in [
        ["--setting-sources", "local"],
        ["--permissions", "read-only"],
    ] {
        let diagnostic = terminal_sequence(
            command(),
            &[
                "--auto-route",
                "--trust-project-instructions",
                restriction[0],
                restriction[1],
                "/doctor",
            ],
            &[exit],
        );
        assert!(diagnostic.status.success(), "{:?}", text(&diagnostic));
        assert!(!text(&diagnostic).1.contains("instruction repair"));
    }
    assert_eq!(std::fs::read_to_string(&local).unwrap(), initial);

    for (reply, expected) in [("no\n", initial), ("yes\n", updated)] {
        let output = terminal_sequence(command(), &args, &[("Type yes to approve: ", reply), exit]);
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(
            stderr.contains("Remove duplicated instruction lines"),
            "{stderr}"
        );
        assert!(
            stderr.contains("CLAUDE.md (1 matches 1, 5 matches 5)"),
            "{stderr}"
        );
        assert_eq!(std::fs::read_to_string(&local).unwrap(), expected);
        assert_eq!(std::fs::read_to_string(&shared).unwrap(), guide);
        assert_eq!(
            std::fs::metadata(&local).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(
            stdout.contains("Start a new session to load the revised instructions."),
            reply == "yes\n"
        );
    }
    assert!(report("project,local").contains("Repeated instruction blocks: 1"));
    let real = workspace.path(".claude/CLAUDE.local.md");
    std::fs::create_dir(real.parent().unwrap()).unwrap();
    let nested_guide = workspace.path(".claude/CLAUDE.md");
    std::fs::write(&real, "Run the workspace checks.\n").unwrap();
    std::fs::write(&nested_guide, "Run the workspace checks.\n").unwrap();
    workspace.git(&["add", ".claude/CLAUDE.md"]);
    workspace.git(&[
        "-c",
        "user.name=Noa Test",
        "-c",
        "user.email=noa@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "Add nested instructions",
    ]);
    std::fs::remove_file(&local).unwrap();
    std::os::unix::fs::symlink(&real, &local).unwrap();
    let diagnostic = terminal_sequence(command(), &args, &[exit]);
    assert!(diagnostic.status.success(), "{:?}", text(&diagnostic));
    assert!(!text(&diagnostic).1.contains("instruction repair"));
    assert_eq!(
        std::fs::read_to_string(&real).unwrap(),
        "Run the workspace checks.\n"
    );
}

#[test]
fn doctor_instruction_repair_rechecks_both_files_after_the_prompt() {
    let workspace = Workspace::new();
    let user = workspace.path("config");
    std::fs::create_dir(&user).unwrap();
    let shared = workspace.path("CLAUDE.md");
    let local = workspace.path("CLAUDE.local.md");
    let duplicate = "Run the workspace checks.\n";
    let edited = "Run the extended checks.\n";
    workspace.init_git();
    std::fs::write(&shared, duplicate).unwrap();
    workspace.git(&["add", "CLAUDE.md"]);
    workspace.git(&[
        "-c",
        "user.name=Noa Test",
        "-c",
        "user.email=noa@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "Add shared instructions",
    ]);
    for changed in [&local, &shared] {
        std::fs::write(&shared, duplicate).unwrap();
        std::fs::write(&local, duplicate).unwrap();
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &user)
            .env("CLAUDE_CONFIG_DIR", &user)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("TERM", "dumb")
            .args([
                "--settings",
                r#"{"permissions":{"disableAutoMode":"disable"}}"#,
            ])
            .current_dir(&workspace.0);
        let path = changed.clone();
        let mut replied = false;
        let output = drive_terminal(
            command,
            &["--auto-route", "--trust-project-instructions", "/doctor"],
            false,
            move |text| {
                if replied {
                    return terminal_prompt(text, "noa-code> ").map(|end| (end, "/exit\n".into()));
                }
                let end = terminal_prompt(text, "Type yes to approve: ")?;
                std::fs::write(&path, edited).unwrap();
                replied = true;
                Some((end, "yes\n".into()))
            },
        );
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(!stdout.contains("Applied:"), "{stdout}");
        assert!(
            stderr.contains("changed after the repair was proposed"),
            "{stderr}"
        );
        assert_eq!(std::fs::read_to_string(changed).unwrap(), edited);
        if changed == &shared {
            assert_eq!(std::fs::read_to_string(&local).unwrap(), duplicate);
        }
    }
}
