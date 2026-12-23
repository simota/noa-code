use super::*;
use crate::managed_sessions;
use noa_code_core::ToolContext;
use noa_code_tools::{PermissionMode, ProtectedPaths};

mod approvals;
mod external_mail;
mod foreground;
mod handoff;
mod hooks;
mod lifecycle;
mod messages;
mod progress;
mod shells;
mod team;
mod team_inbox;

fn spec() -> Spawn {
    Spawn {
        id: managed_sessions::random_session_id().unwrap(),
        description: "Inspect a fixture".into(),
        name: Some("worker".into()),
        agent_type: "reviewer".into(),
        ancestors: Vec::new(),
        depth: 1,
        limit: Some(1),
        transcript: None,
        skill: None,
    }
}
