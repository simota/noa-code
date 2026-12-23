use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use noa_code_tools::hooks::{PeerSocket, PeerSocketEnvironment};
use serde_json::{Map, Value};

use super::command::HookProcessRuntime;
use super::http::HttpHookPolicy;
use super::mcp_tool::Context as McpContext;
use super::model::Runtime as ModelRuntime;
use super::{ClientFactory, ModelHookWorkspace};
use crate::background_tasks::Tasks;

#[derive(Clone, Default)]
pub(crate) struct HookRuntime {
    pub(super) http: Arc<RwLock<HttpHookPolicy>>,
    pub(super) mcp: Arc<OnceLock<McpContext>>,
    pub(super) model: Arc<ModelRuntime>,
    pub(super) command_runtime: Arc<OnceLock<HookProcessRuntime>>,
    isolate_eval_environment: Arc<OnceLock<()>>,
    pub(super) peer_socket: PeerSocketEnvironment,
    pub(super) timings: HookTimings,
}

#[derive(Clone, Default)]
pub(super) struct HookTimings(Arc<RwLock<BTreeMap<String, HookTiming>>>);

#[derive(Clone, Copy, Default)]
pub(crate) struct HookTiming {
    pub(crate) completed: usize,
    pub(crate) longest: Duration,
}

impl HookTimings {
    pub(super) fn record(&self, event: &str, elapsed: Duration) {
        let mut timings = self.0.write().expect("hook timings");
        let timing = timings.entry(event.to_owned()).or_default();
        timing.completed += 1;
        timing.longest = timing.longest.max(elapsed);
    }
}

impl HookRuntime {
    pub(crate) fn bind_peer_socket(&self, socket: Arc<PeerSocket>) {
        self.peer_socket.bind(socket);
    }

    pub(crate) fn isolate_eval_environment(&self) {
        self.isolate_eval_environment.get_or_init(|| ());
    }

    pub(super) fn environment_exclusions(&self) -> &'static [&'static str] {
        if self.isolate_eval_environment.get().is_some() {
            crate::plugins::eval::MODEL_AUTH_ENV
        } else {
            &[]
        }
    }

    pub(crate) fn timings(&self) -> BTreeMap<String, HookTiming> {
        self.timings.0.read().expect("hook timings").clone()
    }

    pub(crate) fn configure_commands(
        &self,
        tasks: Tasks,
        stream_events: bool,
        include_hook_events: bool,
        wait_for_startup: bool,
    ) {
        assert!(
            self.command_runtime
                .set(HookProcessRuntime {
                    tasks,
                    stream_events,
                    include_hook_events,
                    wait_for_startup,
                })
                .is_ok(),
            "hook session runtime is configured once at launch"
        );
    }

    pub(crate) fn bind_hook_session(&self, session_id: Option<&str>) {
        if let Some(runtime) = self.command_runtime.get() {
            runtime.tasks.bind_hook_session(session_id);
        }
    }

    pub(crate) fn configure_model(
        &self,
        factory: Arc<ClientFactory>,
        spend: crate::usage_view::Spend,
        workspace: ModelHookWorkspace,
    ) {
        self.model.configure(factory, spend, workspace);
    }

    pub(crate) fn configure_mcp(&self, connections: crate::mcp::Connections, timeout: Duration) {
        let installed = self.mcp.set(McpContext {
            connections,
            connection_timeout: timeout,
        });
        assert!(
            installed.is_ok(),
            "MCP hook runtime is configured once at launch"
        );
    }

    pub(crate) fn add_settings(&self, settings: &Map<String, Value>, managed: bool) {
        self.http
            .write()
            .expect("HTTP hook policy")
            .add(settings, managed);
    }

    pub(crate) fn replace_http_settings<'a>(
        &self,
        layers: impl IntoIterator<Item = (&'a Map<String, Value>, bool)>,
        parent: Option<&Map<String, Value>>,
    ) {
        let mut policy = HttpHookPolicy::default();
        for (layer, managed) in layers {
            policy.add(layer, managed);
        }
        policy.set_parent(parent);
        *self.http.write().expect("HTTP hook policy") = policy;
    }

    pub(crate) fn configure_parent_http(&self, parent: Option<&Map<String, Value>>) {
        self.http
            .write()
            .expect("HTTP hook policy")
            .set_parent(parent);
    }
}
