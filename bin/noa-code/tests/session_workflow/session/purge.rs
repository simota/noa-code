use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

#[test]
fn purge_previews_and_removes_only_the_selected_projects_local_data() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let other = workspace.path("project-sibling");
    let config = workspace.path("config");
    let state = workspace.path("state/noa-code");
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(project.join("source.txt"), "project source").unwrap();
    std::fs::write(
        project.join(".claude/settings.local.json"),
        r#"{"theme":"dark"}"#,
    )
    .unwrap();
    let ids = [
        ("4bc1ed09-e987-4a68-9de8-01e41a69ab1a", &project),
        ("39c120fc-6046-45c5-a369-23ca47557b4e", &other),
    ];
    for (id, directory) in ids {
        let archive_key: String = directory
            .to_string_lossy()
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
            .collect();
        let archive = config.join("projects").join(archive_key);
        let tasks = config.join("tasks").join(id);
        let backup = config.join("file-history").join(id);
        let session = state.join("sessions").join(id);
        for path in [
            &archive,
            &tasks,
            &backup,
            &session,
            &config.join("debug"),
            &state.join("file-checkpoints"),
        ] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(
            archive.join(format!("{id}.jsonl")),
            format!("{}\n", json!({"cwd":directory,"sessionId":id})),
        )
        .unwrap();
        std::fs::write(tasks.join("1.json"), "{}").unwrap();
        std::fs::write(backup.join("backup"), "saved edit").unwrap();
        std::fs::write(
            config.join("debug").join(format!("{id}.txt")),
            "debug record",
        )
        .unwrap();
        let mut snapshot = std::fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(state.join("file-checkpoints").join(format!("{id}.json")))
            .unwrap();
        serde_json::to_writer(&mut snapshot, &json!({"workspace":directory,"files":{}})).unwrap();
        let saved = noa_code_agent::Session::create(
            &session.join("print.jsonl"),
            noa_code_agent::SessionConfig {
                cwd: directory.clone(),
                provider: "anthropic".into(),
                model: "fixture".into(),
                effort: "low".into(),
                permissions: "manual".into(),
                compaction: false,
                system: String::new(),
                agent: None,
            },
        )
        .unwrap();
        drop(saved);
    }
    let background = state.join("background-sessions").join(ids[0].0);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&background)
        .unwrap();
    let metadata = background.join("job.json");
    let mut file = std::fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(metadata)
        .unwrap();
    serde_json::to_writer(
        &mut file,
        &json!({
            "sessionId":ids[0].0,"cwd":project,"kind":"background","transcript":null,
        }),
    )
    .unwrap();
    drop(file);
    let name = format!("session-{}", &ids[0].0[..8]);
    let team_tasks = config.join("tasks").join(&name);
    let team = config.join("teams").join(&name);
    std::fs::create_dir_all(&team_tasks).unwrap();
    std::fs::create_dir_all(&team).unwrap();
    std::fs::write(
        team_tasks.join(".noa-code-session.json"),
        json!({"sessionId":ids[0].0}).to_string(),
    )
    .unwrap();
    std::fs::write(team_tasks.join(".noa-code-team.lock"), "").unwrap();
    std::fs::write(
        team.join("config.json"),
        json!({"leadSessionId":ids[0].0}).to_string(),
    )
    .unwrap();
    let global = config.join(".claude.json");
    std::fs::write(
        &global,
        json!({
            "theme":"light",
            "projects":{
                (project.to_str().unwrap()):{"hasTrustDialogAccepted":true},
                (other.to_str().unwrap()):{"hasTrustDialogAccepted":true},
            },
        })
        .to_string(),
    )
    .unwrap();
    let history = config.join("history.jsonl");
    std::fs::write(
        &history,
        format!(
            "{}\nmalformed record\n{}\n",
            json!({"project":project,"display":"target prompt"}),
            json!({"project":other,"display":"other prompt"}),
        ),
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .current_dir(&project)
            .arg("purge");
        command
    };
    let preview = command().args(["--dry-run", "."]).output().unwrap();
    assert!(preview.status.success(), "{}", text(&preview).1);
    assert!(text(&preview).0.contains("Dry run:"));
    assert!(background.is_dir());
    assert!(
        std::fs::read_to_string(&history)
            .unwrap()
            .contains("target prompt")
    );
    for conflict in [["--all", "."], ["--all", "-i"]] {
        let rejected = command().args(conflict).output().unwrap();
        assert_eq!(rejected.status.code(), Some(1), "{rejected:?}");
        assert!(background.is_dir());
    }
    let refused = command().arg(".").output().unwrap();
    assert!(!refused.status.success());
    assert!(text(&refused).1.contains("Nothing was deleted"));
    let held =
        std::fs::File::open(state.join("sessions").join(ids[0].0).join("print.jsonl")).unwrap();
    let held = FileLock::try_exclusive(held).unwrap();
    let in_use = command().args(["-y", "."]).output().unwrap();
    assert!(!in_use.status.success());
    assert!(background.is_dir());
    assert!(config.join("tasks").join(ids[0].0).is_dir());
    drop(held);
    let team_lock = std::fs::File::open(team_tasks.join(".noa-code-team.lock")).unwrap();
    let team_lock = FileLock::try_exclusive(team_lock).unwrap();
    let active_team = command().args(["-y", "."]).output().unwrap();
    assert!(!active_team.status.success());
    assert!(team.is_dir());
    assert!(state.join("sessions").join(ids[0].0).is_dir());
    drop(team_lock);

    let removed = command().args(["--yes", "."]).output().unwrap();
    assert!(removed.status.success(), "{}", text(&removed).1);
    for path in [
        background,
        team,
        team_tasks,
        config.join("tasks").join(ids[0].0),
        config.join("debug").join(format!("{}.txt", ids[0].0)),
        config.join("file-history").join(ids[0].0),
        state.join("sessions").join(ids[0].0),
        state
            .join("file-checkpoints")
            .join(format!("{}.json", ids[0].0)),
    ] {
        assert!(!path.exists(), "{path:?}");
    }
    assert!(state.join("sessions").join(ids[1].0).is_dir());
    assert!(config.join("tasks").join(ids[1].0).is_dir());
    let remaining = std::fs::read_to_string(&history).unwrap();
    assert_eq!(
        remaining,
        format!(
            "malformed record\n{}\n",
            json!({"project":other,"display":"other prompt"})
        )
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(&global).unwrap()).unwrap();
    assert_eq!(saved["theme"], "light");
    assert!(saved["projects"].get(project.to_str().unwrap()).is_none());
    assert!(saved["projects"].get(other.to_str().unwrap()).is_some());
    assert!(project.join("source.txt").is_file());
    assert!(project.join(".claude/settings.local.json").is_file());

    let all = command().args(["--all", "-y"]).output().unwrap();
    assert!(all.status.success(), "{}", text(&all).1);
    assert!(!history.exists());
    assert!(!state.join("sessions").join(ids[1].0).exists());
    assert!(!config.join("projects").exists());
    let saved: Value = serde_json::from_slice(&std::fs::read(&global).unwrap()).unwrap();
    assert_eq!(saved, json!({"theme":"light","projects":{}}));
    assert!(project.join("source.txt").is_file());
}

#[test]
fn purge_preserves_linked_data_and_refuses_an_ambiguous_archive() {
    let workspace = Workspace::new();
    let project = workspace.path("project.name");
    let other = workspace.path("project-name");
    let config = workspace.path("config");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let key: String = other
        .to_string_lossy()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let archive = config.join("projects").join(&key);
    let uuid = "72f4d003-d250-480e-8abf-f959a5a66528";
    let other_file = archive.join(format!("{uuid}.jsonl"));
    std::fs::create_dir_all(&archive).unwrap();
    std::fs::write(&other_file, format!("{}\n", json!({"cwd":other}))).unwrap();
    let cmd = || {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .current_dir(&project)
            .arg("purge");
        command
    };
    let collision = cmd().args(["--yes", "."]).output().unwrap();
    assert!(!collision.status.success());
    assert!(
        text(&collision)
            .1
            .contains("Cannot determine which project owns")
    );
    assert!(other_file.is_file());
    let exterior = workspace.path("exterior");
    std::fs::rename(&archive, &exterior).unwrap();
    std::os::unix::fs::symlink(&exterior, &archive).unwrap();
    let linked = cmd().args(["--yes", "."]).output().unwrap();
    assert!(!linked.status.success());
    assert!(exterior.join(format!("{uuid}.jsonl")).is_file());
    assert!(archive.is_symlink());

    let untouched = config.join("projects").join("local-source");
    let owned = config.join("tasks").join(uuid);
    std::fs::create_dir_all(&untouched).unwrap();
    std::fs::create_dir_all(&owned).unwrap();
    std::fs::write(untouched.join("source.txt"), "outside the archive format").unwrap();
    std::fs::write(config.join("tasks/readme.txt"), "keep this").unwrap();
    std::fs::write(owned.join("1.json"), "{}").unwrap();
    let all = cmd().args(["--all", "--yes"]).output().unwrap();
    assert!(all.status.success(), "{}", text(&all).1);
    assert!(!owned.exists());
    assert!(config.join("tasks/readme.txt").is_file());
    assert!(untouched.join("source.txt").is_file());
    assert!(archive.is_symlink());
    assert!(exterior.join(format!("{uuid}.jsonl")).is_file());
}
