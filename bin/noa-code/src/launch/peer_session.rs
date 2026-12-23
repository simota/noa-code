use std::path::PathBuf;
use std::sync::Arc;

use noa_code_tools::PermissionMode;

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::session_start::SessionStart;
use crate::{peer_messaging, print_input, settings};

pub(super) struct PeerSetup {
    pub(super) bypass_available: bool,
    pub(super) _attached_peer_reviews: Option<peer_messaging::AttachedReviews>,
    pub(super) peers: Option<Arc<peer_messaging::Session>>,
}

pub(super) struct PeerContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a LaunchCli,
    pub(super) name: &'a Option<String>,
    pub(super) cwd: &'a PathBuf,
    pub(super) start: &'a SessionStart<'a>,
    pub(super) settings: &'a settings::Settings,
    pub(super) launch_permissions: PermissionMode,
    pub(super) stream: &'a Option<print_input::Stream>,
}

pub(super) fn start_peers(context: PeerContext<'_>) -> PeerSetup {
    let PeerContext {
        options,
        cli,
        name,
        cwd,
        start,
        settings,
        launch_permissions,
        stream,
    } = context;
    let LaunchOptions {
        allow_dangerously_skip_permissions,
        bare,
        restricted,
        explorer,
        safe_mode,
        ref claude_config,
        interactive_terminal,
        print,
        ..
    } = *options;
    let permission_rules = &settings.permissions;
    let directories = &settings.directories;
    let bypass_available =
        launch_permissions == PermissionMode::Full || allow_dangerously_skip_permissions;
    let peers = if !bare && !restricted && !explorer && !safe_mode {
        let peer_name = name.as_deref().or_else(|| {
            start
                .continuing_snapshot()
                .and_then(|saved| saved.name.as_deref())
        });
        peer_messaging::Session::start(
            claude_config.as_deref(),
            cwd,
            peer_name,
            permission_rules.clone(),
            bypass_available && interactive_terminal && !print,
            settings.config_files(),
            peer_messaging::DeliveryReview {
                terminal: interactive_terminal && !print,
                expires: cli.background_input.is_none(),
            },
        )
        .ok()
    } else {
        None
    };
    let _attached_peer_reviews = cli
        .background_input
        .as_ref()
        .zip(peers.as_ref())
        .zip(stream.as_ref())
        .map(|((input, peers), stream)| {
            peer_messaging::AttachedReviews::start(peers.clone(), input.clone(), stream.mcp_host())
        });
    if let Some(socket) = peers
        .as_deref()
        .and_then(peer_messaging::Session::socket_contact)
    {
        directories.bind_peer_socket(socket);
    }
    PeerSetup {
        bypass_available,
        _attached_peer_reviews,
        peers,
    }
}
