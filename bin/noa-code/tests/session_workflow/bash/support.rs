use crate::support::cli::noa_code_command;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;

pub(super) const BASH_FIXTURE_ID: &str = "d063b7b8-38d5-4a38-bef4-9cde4b2c7ed2";

pub(super) fn bash_fixture_output(state: &Workspace, id: &str) -> PathBuf {
    state.path(&format!("noa-code-bash-{id}.output"))
}

pub(super) fn bash_process_fixture(
    state: &Workspace,
    cwd: &Path,
    id: &str,
    script: &str,
) -> (std::process::Child, FileLock, PathBuf) {
    bash_process_fixture_observed(state, cwd, id, script, None)
}

pub(super) fn bash_process_fixture_observed(
    state: &Workspace,
    cwd: &Path,
    id: &str,
    script: &str,
    observation: Option<Value>,
) -> (std::process::Child, FileLock, PathBuf) {
    let directory = state.path(&format!("noa-code/bash-processes/{id}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let owner = std::fs::File::create(directory.join("owner")).unwrap();
    let owner = FileLock::exclusive(owner).unwrap();
    std::fs::File::create(directory.join("receiver")).unwrap();
    std::fs::File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(directory.join("worker.lock"))
        .unwrap();
    let mut command = noa_code_command(None, None);
    let mut child = command
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("AWS_BEARER_TOKEN_BEDROCK", "bedrock-fixture")
        .env("ANTHROPIC_AWS_API_KEY", "aws-workspace-key-fixture")
        .env("ANTHROPIC_IDENTITY_TOKEN", "oidc-identity-fixture")
        .env("ANTHROPIC_IDENTITY_TOKEN_FILE", "oidc-path-fixture")
        .env("ANTHROPIC_FOUNDRY_API_KEY", "foundry-key-fixture")
        .env("ANTHROPIC_FOUNDRY_AUTH_TOKEN", "foundry-token-fixture")
        .env("ANTHROPIC_AUTH_TOKEN", "bearer-fixture")
        .env("CLAUDE_CODE_OAUTH_TOKEN", "oauth-fixture")
        .args(["bash-process-worker", directory.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(std::fs::File::create(bash_fixture_output(state, id)).unwrap())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let cwd = cwd.canonicalize().unwrap();
    let meta = cwd.metadata().unwrap();
    let location = json!({"path":cwd,"device":meta.dev(),"inode":meta.ino()});
    let bash = json!({
        "script":script,"timeout":{"secs":1,"nanos":0},"mode":"workspace-write",
        "protected":[],"directories":[],"workspace":location,"cwd":location,
        "environment":[["NOA_FIXTURE_PREFIX","prefix"]],
        "startup":b"export NOA_FIXTURE_SUFFIX=suffix\n".as_slice(),
    });
    let request = match observation {
        Some(observation) => json!({"bash":bash,"git_observation":observation}),
        None => bash,
    };
    serde_json::to_writer(child.stdin.take().unwrap(), &request).unwrap();
    (child, owner, directory)
}
