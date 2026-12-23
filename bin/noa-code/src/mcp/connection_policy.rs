use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use noa_code_tools::{Approval, ApprovalRequest, PermissionMode, PermissionRules, mcp};
use tokio::sync::{OnceCell, Semaphore};

use crate::settings::DirectorySettings;
use crate::tool_selection::Selection;

use super::catalog::ProfileAccess;
#[cfg(test)]
use super::catalog::TestConnector;
use super::config_files::report_cache_error;
use super::connector::{ConnectorContext, connector, remote_kind};
use super::definition::{Definition, ProjectBlock};
use super::profiles::ProfileConnection;
use super::server_entry::ServerEntry;
use super::server_settings::ProjectPreferences;
use super::{
    DEFAULT_SEARCH_DESCRIPTION_CHARS, DEFAULT_UPFRONT_DESCRIPTION_CHARS, cache, channels, cli,
    elicitation, model_skills, policy, sdk,
};

pub(super) struct ConnectionPolicy {
    pub(super) cwd: PathBuf,
    pub(super) preferences: Option<ProjectPreferences>,
    pub(super) config_home: Option<PathBuf>,
    pub(super) rules: Arc<PermissionRules>,
    pub(super) mode: PermissionMode,
    pub(super) selection: Selection,
    pub(super) approve: Approval,
    pub(super) approve_project: Approval,
    pub(super) project_approval_dialog: Option<bool>,
    pub(super) admission: policy::Rules,
    pub(super) local_slots: Semaphore,
    pub(super) remote_slots: Semaphore,
    pub(super) allowlist_stdio_env: bool,
    pub(super) max_description_chars: Option<usize>,
    pub(super) sdk_no_prefix: bool,
    pub(super) sdk_host: Option<sdk::Host>,
    pub(super) elicitation_hooks: Weak<DirectorySettings>,
    pub(super) elicitation_terminal: bool,
    pub(super) interactive_list_updates: bool,
    pub(super) skill_approval_files: Option<crate::settings::PermissionFiles>,
    pub(super) skill_revocations: Arc<Mutex<BTreeSet<String>>>,
    pub(super) cancel_unanswered_elicitation: bool,
    pub(super) cache: Option<cache::Store>,
    pub(super) profile_access: ProfileAccess,
    pub(super) profile_connections: Mutex<Vec<Weak<ProfileConnection>>>,
    pub(super) channels: Option<channels::Session>,
    pub(super) session_id: Option<String>,
    #[cfg(test)]
    pub(super) test_connector: Option<TestConnector>,
}

impl ConnectionPolicy {
    pub(super) fn upfront_description_limit(&self) -> usize {
        self.max_description_chars
            .unwrap_or(DEFAULT_UPFRONT_DESCRIPTION_CHARS)
    }

    pub(super) fn search_description_limit(&self) -> usize {
        self.max_description_chars
            .unwrap_or(DEFAULT_SEARCH_DESCRIPTION_CHARS)
    }

    pub(super) fn slots_for(&self, definition: &Definition) -> &Semaphore {
        if matches!(remote_kind(&definition.value), Ok(Some(_))) {
            &self.remote_slots
        } else {
            &self.local_slots
        }
    }

    pub(super) fn request_project_approval(
        &self,
        name: &str,
        definition: &Definition,
    ) -> Option<ProjectBlock> {
        let label = definition.label(name);
        let value = &definition.value;
        let target = value.get("url").map_or_else(
            || {
                value["command"]
                    .as_str()
                    .unwrap_or("unknown command")
                    .to_owned()
            },
            |url| {
                url.as_str()
                    .and_then(|url| remote_kind(value).ok().flatten()?.endpoint(url).ok())
                    .map_or_else(
                        || "remote MCP server".into(),
                        |url| url.origin().ascii_serialization(),
                    )
            },
        );
        let target = format!("{label} ({target})");
        if definition.source == "project"
            && let Some(rich) = self.project_approval_dialog
            && let Some(preferences) = &self.preferences
        {
            return match cli::prompt_project_choice(&target, rich) {
                cli::ProjectDecision::AllowOnce => None,
                cli::ProjectDecision::Skip => Some(ProjectBlock::Approval),
                cli::ProjectDecision::Remember(allowed) => {
                    match cli::save_project_choice(preferences, name, allowed) {
                        Ok(()) => (!allowed).then_some(ProjectBlock::Rejected),
                        Err(error) => {
                            eprintln!("noa-code: {error}");
                            Some(ProjectBlock::Approval)
                        }
                    }
                }
            };
        }
        let approved = (self.approve_project)(ApprovalRequest::Tool {
            name: "MCP project server from .mcp.json",
            target: &target,
        });
        (!approved).then_some(ProjectBlock::Approval)
    }

    pub(super) fn save_enabled(
        &self,
        name: &str,
        label: &str,
        enabled: bool,
    ) -> Result<(), String> {
        let preferences = self
            .preferences
            .as_ref()
            .ok_or("cannot locate the MCP configuration directory")?;
        cli::set_project_disabled(
            &preferences.path,
            &preferences.project,
            (name, label),
            !enabled,
        )
    }

    pub(super) fn permits(&self, name: &str) -> bool {
        self.selection.permits(name) && self.rules.permits_tool(name)
    }

    pub(super) fn cache_key(
        &self,
        name: &str,
        definition: &Definition,
    ) -> Option<(&cache::Store, String)> {
        let cache = self.cache.as_ref()?;
        Some((cache, cache.key(&self.cwd, name, definition)?))
    }

    pub(super) fn cached(&self, name: &str, definition: &Definition) -> Option<cache::Hit> {
        let (cache, key) = self.cache_key(name, definition)?;
        cache.get(&key, name)
    }

    pub(super) fn clear_cache(&self, name: &str, definition: &Definition) {
        if let Some((cache, key)) = self.cache_key(name, definition)
            && let Err(error) = cache.clear(&key)
        {
            report_cache_error(&error);
        }
    }

    pub(super) fn permits_cached(&self, name: &str) -> bool {
        self.permits(name) && mcp::remote_tool_available(name, &self.rules, self.mode)
    }

    pub(super) fn profile_connection(
        &self,
        cwd: &Path,
        name: String,
        definition: Arc<Definition>,
    ) -> Arc<ProfileConnection> {
        let mut pool = self
            .profile_connections
            .lock()
            .expect("agent MCP connections");
        pool.retain(|entry| entry.strong_count() > 0);
        if let Some(lease) = pool.iter().filter_map(Weak::upgrade).find(|entry| {
            entry.cwd == cwd
                && entry.name == name
                && entry.definition.value == definition.value
                && entry.definition.declaration == definition.declaration
        }) {
            return lease;
        }
        let lease = Arc::new(ProfileConnection {
            cwd: cwd.to_owned(),
            name,
            definition,
            entry: OnceCell::new(),
        });
        pool.push(Arc::downgrade(&lease));
        lease
    }

    pub(super) async fn discover(
        &self,
        name: &str,
        definition: Arc<Definition>,
        cwd: &Path,
        slots: &Semaphore,
    ) -> ServerEntry {
        if definition.url_placeholder() {
            return ServerEntry::unavailable(definition, "pending", None);
        }
        let _slot = slots.acquire().await.expect("MCP connection slots");
        let timeout = definition.value["timeout"].as_u64();
        let connector = self.server_connector(name, &definition, cwd);
        #[cfg(test)]
        let connector = self
            .test_connector
            .as_ref()
            .map_or(connector, |connect| Ok(connect()));
        let connector = match connector {
            Ok(connector) => connector,
            Err(error) => {
                return ServerEntry::unavailable(definition, "failed", Some(error));
            }
        };
        let elicitation = self.elicitation_handler(name, &definition, cwd);
        let roots = (!definition.sdk()).then(|| {
            mcp::WorkspaceRoots::new(cwd.to_owned(), self.rules.clone(), |path| {
                reqwest::Url::from_file_path(path).ok().map(Into::into)
            })
        });
        let discovered = match mcp::Discovered::open_session_with_skills(
            name,
            connector,
            timeout,
            elicitation,
            self.interactive_list_updates,
            roots,
            model_skills::observe_approvals(self, name, &definition, cwd),
        )
        .await
        {
            Ok(discovered) => discovered,
            Err(error) => return discovery_failure(definition, &error),
        };
        let control = discovered.connection_control();
        ServerEntry {
            state: "connected",
            definition,
            detail: None,
            control: Some(control),
            pending: None,
            cached: None,
            initial_connection: false,
            project_block: None,
        }
    }

    fn server_connector(
        &self,
        name: &str,
        definition: &Definition,
        cwd: &Path,
    ) -> Result<Box<dyn mcp::Connector>, String> {
        if let Some(policies) = &definition.sdk_tools {
            self.sdk_host
                .as_ref()
                .map(|host| host.connector(name, cwd, policies.clone(), self.sdk_no_prefix))
                .ok_or_else(|| "SDK MCP servers require a streaming host".to_owned())
        } else {
            connector(
                name,
                definition,
                ConnectorContext {
                    cwd,
                    config_home: self.config_home.as_deref(),
                    trust_file: self
                        .preferences
                        .as_ref()
                        .map(|preferences| preferences.path.as_path()),
                    warn_untrusted: self.project_approval_dialog.is_none(),
                    allowlist_stdio_env: self.allowlist_stdio_env,
                    channel: self
                        .channels
                        .as_ref()
                        .and_then(|session| session.listener(name, definition)),
                    session_id: self.session_id.clone().or_else(|| {
                        self.elicitation_hooks
                            .upgrade()
                            .and_then(|directories| directories.shell_session_id())
                    }),
                },
            )
        }
    }

    fn elicitation_handler(
        &self,
        name: &str,
        definition: &Definition,
        cwd: &Path,
    ) -> Option<Arc<dyn mcp::ElicitationHandler>> {
        (!definition.sdk()
            && (self.sdk_host.is_some()
                || self.elicitation_terminal
                || self.cancel_unanswered_elicitation
                || self.elicitation_hooks.upgrade().is_some_and(|directories| {
                    directories
                        .turn_hooks(elicitation::EVENT, name)
                        .next()
                        .is_some()
                })))
        .then(|| {
            elicitation::handler(
                self.elicitation_hooks.clone(),
                name.to_owned(),
                cwd.to_owned(),
                self.sdk_host.clone(),
                self.cancel_unanswered_elicitation,
            )
        })
    }
}

fn discovery_failure(definition: Arc<Definition>, error: &io::Error) -> ServerEntry {
    let state = if error
        .get_ref()
        .and_then(|error| error.downcast_ref::<mcp::AuthenticationError>())
        .is_some_and(mcp::AuthenticationError::requires_sign_in)
    {
        "needs-auth"
    } else {
        "failed"
    };
    let detail = if matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
    ) {
        "Connection closed".into()
    } else {
        error.to_string()
    };
    ServerEntry::unavailable(definition, state, Some(detail))
}
