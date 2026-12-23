use crate::support::workspace::Workspace;
use serde_json::json;

pub(super) fn trust_mcp_workspace(workspace: &Workspace) {
    std::fs::create_dir_all(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/.claude.json"),
        json!({"projects":{(workspace.0.to_str().unwrap()):{"hasTrustDialogAccepted":true}}})
            .to_string(),
    )
    .unwrap();
}
