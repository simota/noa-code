use crate::support::workspace::Workspace;
use std::io::Write;
use std::path::{Path, PathBuf};

pub(super) fn append_torn_tail(path: &Path) {
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(b"{\"message\":")
        .unwrap();
}

pub(super) fn save_pull_request_session(
    storage: &Workspace,
    workspace: &Workspace,
    id: &str,
    name: &str,
    messages: &[noa_code_core::Message],
) -> PathBuf {
    let path = storage.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut journal = noa_code_agent::Session::save(
        &path,
        noa_code_agent::SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "Pull request fixture".into(),
            agent: None,
        },
        messages,
        Some(&noa_code_core::StopReason::EndTurn),
    )
    .unwrap()
    .into_journal();
    journal.rename(name).unwrap();
    path
}
