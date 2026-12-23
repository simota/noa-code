use std::io::{self, IsTerminal, Write};
use std::path::Path;

use noa_code_agent::InstructionSources;
use serde_json::Value;

use crate::paths::claude_config_dir;
use crate::{mcp, settings, tui};

pub(crate) enum WorkspaceApproval {
    Trusted { grants: bool },
    Declined,
    Cancelled,
}

pub(crate) fn approve_workspace(
    cwd: &Path,
    config: Option<&Path>,
    sources: InstructionSources,
    inherited_trust: bool,
    rich: bool,
) -> io::Result<WorkspaceApproval> {
    let grants_trusted = settings::workspace_permissions_trusted(cwd, config);
    let trusted = inherited_trust || settings::workspace_trusted(cwd, config);
    if grants_trusted {
        return Ok(WorkspaceApproval::Trusted { grants: true });
    }
    let review = settings::workspace_permission_review(cwd, config, sources, trusted);
    if trusted && review.is_empty() {
        return Ok(WorkspaceApproval::Trusted { grants: false });
    }
    let scope = settings::workspace_permission_scope(cwd);
    match tui::confirm_workspace(cwd, &scope, &review, rich)? {
        Some(false) => return Ok(WorkspaceApproval::Declined),
        None => return Ok(WorkspaceApproval::Cancelled),
        Some(true) => {}
    }
    if !settings::is_home_workspace(cwd)
        && let Some(path) = mcp::global_config(config)
        && let Err(error) = settings::remember_workspace_trust(&path, &scope)
    {
        eprintln!(
            "Workspace approved for this session. Could not save trust: {}",
            tui::safe_text(&error.to_string())
        );
    }
    Ok(WorkspaceApproval::Trusted { grants: true })
}

pub(crate) fn trust_background_workspace(cwd: &Path, explicitly_trusted: bool) -> io::Result<()> {
    let trusted = explicitly_trusted || saved_workspace_trust(cwd, claude_config_dir().as_deref());
    if !trusted {
        if !io::stdin().is_terminal() {
            return Err(io::Error::other(
                "Workspace not trusted. Use --trust-project-instructions to approve this workspace.",
            ));
        }
        let name = tui::safe_text(&cwd.to_string_lossy());
        eprint!("Trust {name} for this background session? [y/N] ");
        io::stderr().flush()?;
        let mut answer = String::new();
        tui::read_terminal_line(&io::stdin(), &mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Err(io::Error::other("Workspace not trusted."));
        }
    }
    Ok(())
}

pub(crate) fn saved_workspace_trust(cwd: &Path, config_home: Option<&Path>) -> bool {
    mcp::global_config(config_home)
        .and_then(|file| settings::read_file(&file, None).ok())
        .and_then(|contents| serde_json::from_slice::<Value>(&contents).ok())
        .is_some_and(|config| {
            cwd.to_str()
                .is_some_and(|root| config["projects"][root]["hasTrustDialogAccepted"] == true)
        })
}
