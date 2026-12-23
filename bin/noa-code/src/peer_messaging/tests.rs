use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noa_code_core::{Block, StopReason, Tool, ToolContext};
use noa_code_tools::{ClaudePermissionMode, PermissionRules};
use serde_json::{Map, json};
use tokio::io::BufReader;

use super::inbox::{idle_requests, queued, record_recent_message, update_inbox};
use super::peers::mention_references;
use super::socket::{bind_inbox_socket, read_frame, read_socket_message};
use super::*;
use crate::settings;

mod delivery;
mod idle_watch;
mod mentions;
mod socket;
mod tools;

fn open(root: &Path, name: &str, inbound: Option<Inbound>) -> Arc<Session> {
    open_with_review(root, name, inbound, false)
}

fn open_with_review(
    root: &Path,
    name: &str,
    inbound: Option<Inbound>,
    terminal: bool,
) -> Arc<Session> {
    let launch = inbound.map(|inbound| {
        (
            "peer fixture".into(),
            json!({"crossSessionInbound": inbound.label()})
                .as_object()
                .unwrap()
                .clone(),
        )
    });
    let settings = settings::Settings::load_with_managed(
        root,
        None,
        noa_code_agent::InstructionSources::ALL,
        launch,
        &root.join("policy"),
    )
    .unwrap();
    Session::start_at(
        &root.join("peers"),
        root,
        Some(name),
        Arc::new(PermissionRules::default()),
        false,
        settings.config_files(),
        DeliveryReview {
            terminal,
            expires: true,
        },
    )
    .unwrap()
}
