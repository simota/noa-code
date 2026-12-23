use std::path::Path;

use noa_code_tools::{ApprovalRequest, ClaudePermissionMode};
use serde_json::Value;

use super::label;
use crate::tui;

pub(crate) fn offer_auto_default(
    permissions: &crate::permission_controls::Controls,
    allows_update: impl Fn(&Path) -> bool,
    approve: impl FnOnce(ApprovalRequest<'_>) -> bool,
) {
    let Some(path) = permissions
        .auto_default_path()
        .filter(|path| allows_update(path))
    else {
        return;
    };
    let Ok(reviewed) = permissions.personal_default_mode(&path) else {
        return;
    };
    if reviewed.as_ref().and_then(Value::as_str) == Some(ClaudePermissionMode::Auto.name()) {
        return;
    }
    let destination = label(&path);
    let proposal = format!(
        "Set your default permission mode to auto in {destination}. In new sessions using this default, a classifier reviews tool calls that would normally require approval."
    );
    if !approve(ApprovalRequest::Tool {
        name: "permission default",
        target: &proposal,
    }) {
        return;
    }
    if !allows_update(&path) {
        eprintln!("Permissions changed before the default could be saved.");
        return;
    }
    match permissions.save_auto_default(&path, reviewed.as_ref()) {
        Ok(()) => println!("Saved auto as the personal default in {destination}."),
        Err(error) => eprintln!(
            "Cannot save the permission default: {}",
            tui::safe_text(&error.to_string())
        ),
    }
}

pub(crate) fn offer_read_permissions(
    cwd: &Path,
    permissions: &crate::permission_controls::Controls,
    allows_update: impl Fn(&Path) -> bool,
    mut approve: impl FnMut(ApprovalRequest<'_>) -> bool,
) {
    let Some(path) = permissions
        .local_permission_path()
        .filter(|path| allows_update(path))
    else {
        return;
    };
    let destination = label(path);
    for (command, count) in permissions.doctor_read_suggestions(cwd) {
        let rule = format!("Bash({command})");
        let proposal = format!("Add {rule} to {destination} after {count} denied calls");
        if !approve(ApprovalRequest::Tool {
            name: "read-only permission",
            target: &proposal,
        }) {
            continue;
        }
        if !allows_update(path) {
            eprintln!("Permissions changed before the rule could be saved.");
            continue;
        }
        match permissions.approve_doctor_read_command(cwd, &command) {
            Ok(()) => println!("Pre-approved {rule} in {destination}."),
            Err(error) => eprintln!(
                "Cannot save the read-only permission: {}",
                tui::safe_text(&error)
            ),
        }
    }
}
