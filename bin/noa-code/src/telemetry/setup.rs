use super::vcs;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, RwLock};

use serde_json::Value;

use super::attributes::build_resource_attributes;
use super::clock::now_unix_nano;
use super::config::TelemetryConfig;
use super::headers_helper::OtelHeadersHelper;
use super::trace::random_uuid_v4;
use super::{ActiveTraceState, Telemetry, TelemetryInner, TelemetryState};

impl Telemetry {
    pub(crate) fn disabled() -> Self {
        Self { inner: None }
    }

    pub(crate) fn new(
        config: TelemetryConfig,
        session_id: String,
        cwd: &Path,
        config_dir: Option<&Path>,
        user_system_prompt: Option<String>,
    ) -> Self {
        if !config.enabled {
            return Self::disabled();
        }
        let user_id = load_or_create_user_id(config_dir);
        let declared_vcs_url = config
            .resource_attributes
            .iter()
            .any(|(k, _)| k == "vcs.repository.url.full");
        let repository = if config.include_repository && !declared_vcs_url {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            vcs::detect(cwd, home.as_deref())
        } else {
            None
        };
        let resource_attrs = build_resource_attributes(&config);
        let terminal_type = std::env::var("TERM_PROGRAM")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let headers_helper = config
            .headers_helper
            .clone()
            .map(|command| OtelHeadersHelper::new(command, cwd, config.headers_helper_debounce_ms));
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        let loopback_client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap_or_default();
        Self {
            inner: Some(Arc::new(TelemetryInner {
                config,
                session_id: RwLock::new(session_id),
                user_id,
                start_time_unix_nano: now_unix_nano(),
                resource_attrs,
                repository,
                terminal_type,
                user_system_prompt,
                user_system_prompt_emitted: AtomicBool::new(false),
                emitted_system_prompts: Mutex::new(BTreeSet::new()),
                event_sequence: AtomicU64::new(0),
                interaction_sequence: AtomicU64::new(0),
                state: Mutex::new(TelemetryState::default()),
                active_trace: RwLock::new(ActiveTraceState::default()),
                headers_helper,
                client,
                loopback_client,
            })),
        }
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.inner.is_some()
    }

    pub(crate) fn detailed_beta_tracing(&self) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.config.detailed_beta_tracing)
    }
}

fn load_or_create_user_id(config_dir: Option<&Path>) -> String {
    let path = config_dir.and_then(|dir| {
        if dir == Path::new("/dev/null") {
            return None;
        }
        dir.parent().map(|parent| parent.join(".claude.json"))
    });
    if let Some(path) = &path
        && let Ok(bytes) = fs::read(path)
        && let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes)
        && let Some(id) = map.get("userID").and_then(Value::as_str)
        && !id.is_empty()
    {
        return id.to_owned();
    }
    random_uuid_v4()
}
