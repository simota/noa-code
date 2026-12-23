use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::json;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn team_pane_client_exits_when_its_background_worker_loses_ownership() {
    let state = Workspace::new();
    let team = state.path("team");
    let id = "f9c3848a-2808-4755-bf28-d0024cf64370";
    let endpoint = team.join("panes").join(id);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&endpoint)
        .unwrap();
    for (file, contents) in [("name", "reviewer"), ("output", "Existing pane output\n")] {
        let mut private = std::fs::File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(endpoint.join(file))
            .unwrap();
        private.write_all(contents.as_bytes()).unwrap();
    }
    let owner_path = state.path("worker.lock");
    let owner = std::fs::File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&owner_path)
        .unwrap();
    let owner = FileLock::exclusive(owner).unwrap();
    let meta = owner.metadata().unwrap();
    let mut record = std::fs::File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(endpoint.join("run-owner"))
        .unwrap();
    serde_json::to_writer(
        &mut record,
        &json!({
            "path": owner_path.as_os_str().as_bytes(), "device": meta.dev(), "inode": meta.ino(),
        }),
    )
    .unwrap();
    drop(record);
    let mut client = noa_code_command(None, None)
        .arg("team-pane")
        .arg(&team)
        .arg(id)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = client.stdin.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !endpoint.join("ready").is_file() {
        if Instant::now() >= deadline {
            let _ = client.kill();
            panic!(
                "pane did not start: {}",
                text(&client.wait_with_output().unwrap()).1
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    input
        .write_all(b"unfinished draft without a newline")
        .unwrap();
    drop(owner);
    let deadline = Instant::now() + Duration::from_secs(3);
    while client.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            client.kill().unwrap();
            client.wait().unwrap();
            panic!("the pane stayed open with no owner");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let result = client.wait_with_output().unwrap();
    assert!(result.status.success(), "{}", text(&result).1);
    assert!(endpoint.join("closed").is_file());
}
