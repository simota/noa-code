use std::fs::{self, DirBuilder, File, OpenOptions};
use std::future::Future;
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noa_code_core::file_lock::{FileLock, LockError};
use noa_code_core::read_path::open_canonical_regular_file;
use reqwest::{
    Url,
    header::{HeaderMap, HeaderValue},
};
use serde_json::{Map, Value, json};

use crate::mcp::{Declaration, Definition, server_name};

const MAX_FILE: usize = 256 * 1024;

#[derive(Clone)]
pub(in crate::mcp) struct Entry {
    files: Store,
    key: String,
    client_key: Option<String>,
    resource: Url,
    registration: Option<Arc<SavedRegistration>>,
    rejected: Arc<Mutex<Option<HeaderValue>>>,
}

#[derive(Clone)]
struct Store {
    root: PathBuf,
    name: String,
}

struct SavedRegistration {
    path: PathBuf,
    project: Option<String>,
    expected: Value,
    project_file: bool,
}

impl SavedRegistration {
    fn for_definition(profile: Option<&Path>, definition: &Definition) -> Option<Self> {
        let (path, project, project_file) = match (definition.source, &definition.declaration) {
            ("user", _) => (crate::mcp::global_config(profile)?, None, false),
            ("local", Declaration::Directory(path)) => (
                crate::mcp::global_config(profile)?,
                Some(path.to_str()?.to_owned()),
                false,
            ),
            ("project", Declaration::Directory(path)) => (path.join(".mcp.json"), None, true),
            _ => return None,
        };
        Some(Self {
            path: std::path::absolute(path).ok()?,
            project,
            expected: definition.value.clone(),
            project_file,
        })
    }

    fn current(&self, name: &str) -> io::Result<Option<Value>> {
        let root = self
            .project_file
            .then(|| self.path.parent().expect("MCP configuration directory"));
        let file = crate::mcp::config_file(&self.path, root).map_err(io::Error::other)?;
        Ok(file.and_then(|file| {
            let registration = self
                .project
                .as_ref()
                .map_or(&file, |project| &file["projects"][project]);
            registration["mcpServers"].get(name).cloned()
        }))
    }
}

pub(in crate::mcp) struct RegistrationRemoval {
    files: Store,
    _lock: FileLock,
}

impl RegistrationRemoval {
    pub(in crate::mcp) async fn prepare(name: &str) -> Result<Option<Self>, String> {
        let Some(files) = Store::named(name) else {
            return Ok(None);
        };
        let state = files.path().symlink_metadata().or_else(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                files.lock_path().symlink_metadata()
            } else {
                Err(error)
            }
        });
        match state {
            Ok(_) => {
                let lock = files.lock().await.map_err(store_error)?;
                Ok(Some(Self { files, _lock: lock }))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(store_error(error)),
        }
    }

    pub(in crate::mcp) fn clear(
        &self,
        profile: Option<&Path>,
        definition: &Definition,
    ) -> io::Result<()> {
        let Some(identity) = Store::declaration_identity(profile, definition) else {
            return Err(io::Error::other(
                "Cannot identify this MCP OAuth registration",
            ));
        };
        let mut entries = self.files.entries()?;
        let before = entries.len();
        entries.retain(|key, _| !belongs_to_registration(key, &identity));
        if entries.len() != before {
            self.files.replace(entries)?;
        }
        Ok(())
    }

    pub(in crate::mcp) fn clear_after_removal(
        &self,
        profile: Option<&Path>,
        definition: &Definition,
    ) -> io::Result<()> {
        if let Some(registration) = SavedRegistration::for_definition(profile, definition)
            && registration.current(&self.files.name)?.is_none()
        {
            self.clear(profile, definition)?;
        }
        Ok(())
    }
}

pub(super) struct RegisteredClient {
    pub(super) password: String,
    authority: Option<(Url, Url)>,
}

pub(super) struct PendingScope {
    pub(super) challenge: super::Challenge,
    pub(super) issuer: Option<Url>,
    pub(super) token: Option<Url>,
}

impl RegisteredClient {
    pub(super) fn matches_authority(&self, issuer: &Url, token: &Url) -> bool {
        self.authority
            .as_ref()
            .is_none_or(|(saved_issuer, saved_token)| {
                saved_issuer == issuer && saved_token == token
            })
    }
}

impl Entry {
    pub(in crate::mcp) fn configured(
        profile: Option<&Path>,
        name: &str,
        definition: &Definition,
        resource: &Url,
    ) -> Option<Self> {
        let (files, mut identity) = Store::for_definition(profile, name, definition)?;
        let oauth = &definition.value["oauth"];
        let marker = oauth[super::CLIENT_SECRET_ID].as_str();
        let client_key = marker.map(|marker| registered_key(&identity, marker));
        identity.extend([
            json!(resource.as_str()),
            oauth["clientId"].clone(),
            oauth["callbackPort"].clone(),
            oauth["authServerMetadataUrl"].clone(),
            oauth["scopes"].clone(),
        ]);
        if let Some(marker) = marker {
            identity.push(json!(marker));
        }
        Some(Self {
            files,
            key: Value::Array(identity).to_string(),
            client_key,
            resource: resource.clone(),
            registration: SavedRegistration::for_definition(profile, definition).map(Arc::new),
            rejected: Arc::default(),
        })
    }

    pub(in crate::mcp) fn exists(&self) -> bool {
        self.load().ok().flatten().is_some()
    }

    pub(in crate::mcp) fn has_oauth_state(&self) -> bool {
        self.files.entries().is_ok_and(|entries| {
            entries.contains_key(&self.key) || entries.contains_key(&scope_key(&self.key))
        })
    }

    pub(in crate::mcp) fn client_is_registered(&self) -> bool {
        self.registered_client().ok().flatten().is_some()
    }

    pub(in crate::mcp) fn login_identity(&self) -> Option<String> {
        self.load().ok().flatten()?["login_id"]
            .as_str()
            .map(str::to_owned)
    }

    pub(in crate::mcp) async fn authorization(
        &self,
        headers: &HeaderMap,
    ) -> io::Result<Option<HeaderValue>> {
        let mut entries = self.files.entries()?;
        self.check_pending_scope(&entries)?;
        let Some(saved) = entries.remove(&self.key) else {
            return Ok(None);
        };
        let rejected = self.rejected.lock().expect("MCP OAuth rejection").take();
        let should_refresh = |saved: &Value| {
            expired(saved)
                || rejected.as_ref().is_some_and(|header| {
                    saved["access_token"]
                        .as_str()
                        .and_then(|token| super::bearer(token).ok())
                        .as_ref()
                        == Some(header)
                })
        };
        let saved = if should_refresh(&saved) {
            let _lock = self.files.lock().await?;
            let mut entries = self.files.entries()?;
            self.check_pending_scope(&entries)?;
            let Some(saved) = entries.get(&self.key) else {
                return Ok(None);
            };
            if should_refresh(saved) {
                let registered = self.read_client(&entries)?;
                let refreshed = super::refresh(&self.resource, headers, saved, registered.as_ref())
                    .await
                    .map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            noa_code_tools::mcp::AuthenticationError {
                                http_status: 401,
                                action: noa_code_tools::mcp::AuthenticationAction::Authenticate,
                                scope: None,
                            },
                        )
                    })?;
                entries.insert(self.key.clone(), refreshed.clone());
                self.files.write(entries)?;
                refreshed
            } else {
                saved.clone()
            }
        } else {
            saved
        };
        let token = saved["access_token"]
            .as_str()
            .ok_or_else(|| io::Error::other("Invalid stored MCP OAuth token"))?;
        super::bearer(token).map(Some).map_err(io::Error::other)
    }

    pub(in crate::mcp) fn reject(&self, header: &HeaderValue) -> bool {
        if self
            .load()
            .ok()
            .flatten()
            .is_none_or(|value| !value["refresh_token"].is_string())
        {
            return false;
        }
        *self.rejected.lock().expect("MCP OAuth rejection") = Some(header.clone());
        true
    }

    pub(in crate::mcp) async fn remember_scope(
        &self,
        header: Option<&HeaderValue>,
        challenge: &super::Challenge,
    ) -> io::Result<()> {
        let _lock = self.files.lock().await?;
        if !self.registration_is_current()? {
            return Ok(());
        }
        let mut entries = self.files.entries()?;
        let saved = entries.get(&self.key);
        let access = saved
            .and_then(|saved| saved["access_token"].as_str())
            .and_then(|token| super::bearer(token).ok());
        if access.as_ref() != header || saved.is_some() != header.is_some() {
            return Ok(());
        }
        let metadata = challenge
            .metadata
            .as_deref()
            .filter(|location| super::endpoint(location).is_ok());
        let pending = json!({"scope":challenge.scope,"resource_metadata":metadata});
        let key = scope_key(&self.key);
        if entries.get(&key) != Some(&pending) {
            entries.insert(key, pending);
            self.files.write(entries)?;
        }
        Ok(())
    }

    fn check_pending_scope(&self, entries: &Map<String, Value>) -> io::Result<()> {
        if let Some(pending) = entries.get(&scope_key(&self.key)) {
            return Err(
                noa_code_tools::mcp::AuthenticationError::insufficient_scope(
                    pending["scope"].as_str().and_then(super::scope_list),
                ),
            );
        }
        Ok(())
    }

    pub(super) fn pending_scope(&self) -> Result<Option<PendingScope>, String> {
        let entries = self.files.entries().map_err(store_error)?;
        let Some(pending) = entries.get(&scope_key(&self.key)) else {
            return Ok(None);
        };
        let saved = entries.get(&self.key).unwrap_or(&Value::Null);
        Ok(Some(PendingScope {
            challenge: super::Challenge {
                metadata: pending["resource_metadata"]
                    .as_str()
                    .filter(|value| super::endpoint(value).is_ok())
                    .map(str::to_owned),
                scope: pending["scope"].as_str().and_then(super::scope_list),
                insufficient_scope: true,
            },
            issuer: saved["issuer"].as_str().map(super::endpoint).transpose()?,
            token: saved["token_endpoint"]
                .as_str()
                .map(super::endpoint)
                .transpose()?,
        }))
    }

    pub(in crate::mcp) async fn save(&self, token: Value) -> Result<(), String> {
        let _lock = self.files.lock().await.map_err(store_error)?;
        if !self.registration_is_current().map_err(store_error)? {
            return Err("MCP server registration changed during sign-in".into());
        }
        let mut entries = self.files.entries().map_err(store_error)?;
        self.read_client(&entries).map_err(store_error)?;
        entries.remove(&scope_key(&self.key));
        entries.insert(self.key.clone(), token);
        self.files.write(entries).map_err(store_error)
    }

    pub(super) async fn clear(
        &self,
        metadata_override: Option<&str>,
        resolve_headers: impl Future<Output = Result<HeaderMap, String>>,
    ) -> Result<bool, String> {
        let pending = scope_key(&self.key);
        let entries = self.files.entries().map_err(store_error)?;
        if !entries.contains_key(&self.key) && !entries.contains_key(&pending) {
            return Ok(false);
        }
        let (removed, saved, registered) = {
            let _lock = self.files.lock().await.map_err(store_error)?;
            let mut entries = self.files.entries().map_err(store_error)?;
            let saved = entries.remove(&self.key);
            let removed = entries.remove(&pending).is_some() || saved.is_some();
            let registered = if saved.is_some() {
                self.read_client(&entries)
            } else {
                Ok(None)
            };
            if removed {
                self.files.replace(entries).map_err(store_error)?;
            }
            (removed, saved, registered)
        };
        if let Some(saved) = saved {
            let result = match registered {
                Ok(registered) => {
                    super::revoke(
                        &self.resource,
                        &saved,
                        registered.as_ref(),
                        metadata_override,
                        resolve_headers,
                    )
                    .await
                }
                Err(error) => Err(store_error(error)),
            };
            if let Err(error) = result {
                eprintln!(
                    "MCP OAuth sign-in was cleared locally, but token revocation failed: {error}"
                );
            }
        }
        Ok(removed)
    }

    pub(in crate::mcp) async fn register_client(&self, password: &str) -> Result<(), String> {
        let key = self
            .client_key
            .as_ref()
            .ok_or("OAuth client registration ID is missing")?;
        let _lock = self.files.lock().await.map_err(store_error)?;
        let mut entries = self.files.entries().map_err(store_error)?;
        if entries.contains_key(key) {
            return Err("This MCP OAuth client registration already exists".into());
        }
        entries.insert(
            key.clone(),
            json!({"bound_to":self.key,"password":password}),
        );
        self.files.write(entries).map_err(store_error)
    }

    pub(in crate::mcp) async fn forget_client(
        profile: Option<&Path>,
        name: &str,
        definition: &Definition,
    ) -> Result<(), String> {
        let Some(marker) = definition.value["oauth"][super::CLIENT_SECRET_ID].as_str() else {
            return Ok(());
        };
        let (files, identity) = Store::for_definition(profile, name, definition)
            .ok_or("Cannot locate this MCP OAuth client registration")?;
        let key = registered_key(&identity, marker);
        files.forget_client(&key).await.map_err(store_error)
    }

    pub(super) fn registered_client(&self) -> Result<Option<RegisteredClient>, String> {
        self.read_client(&self.files.entries().map_err(store_error)?)
            .map_err(|error| error.to_string())
    }

    pub(super) async fn bind_client(
        &self,
        issuer: &Url,
        token: &Url,
    ) -> Result<RegisteredClient, String> {
        let key = self
            .client_key
            .as_ref()
            .ok_or("OAuth client registration ID is missing")?;
        let _lock = self.files.lock().await.map_err(store_error)?;
        let mut entries = self.files.entries().map_err(store_error)?;
        let client = self
            .read_client(&entries)
            .map_err(|error| error.to_string())?
            .ok_or("MCP OAuth client registration is missing")?;
        if !client.matches_authority(issuer, token) {
            return Err(super::CHANGED_AUTHORITY.into());
        }
        if client.authority.is_none() {
            let registration = entries
                .get_mut(key)
                .expect("checked MCP OAuth client registration");
            registration["issuer"] = json!(issuer.as_str());
            registration["token_endpoint"] = json!(token.as_str());
            self.files.write(entries).map_err(store_error)?;
        }
        Ok(client)
    }

    fn read_client(&self, entries: &Map<String, Value>) -> io::Result<Option<RegisteredClient>> {
        let Some(key) = &self.client_key else {
            return Ok(None);
        };
        let value = entries
            .get(key)
            .filter(|value| value["bound_to"] == self.key)
            .ok_or_else(|| {
                io::Error::other(
                    "MCP OAuth client secret is unavailable for this server definition",
                )
            })?;
        let password = value["password"]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| io::Error::other("Invalid stored MCP OAuth client secret"))?;
        let authority = match (value["issuer"].as_str(), value["token_endpoint"].as_str()) {
            (None, None) => None,
            (Some(issuer), Some(token)) => Some((
                super::endpoint(issuer).map_err(io::Error::other)?,
                super::endpoint(token).map_err(io::Error::other)?,
            )),
            _ => {
                return Err(io::Error::other(
                    "Invalid stored MCP OAuth authorization server",
                ));
            }
        };
        Ok(Some(RegisteredClient {
            password: password.to_owned(),
            authority,
        }))
    }

    fn load(&self) -> io::Result<Option<Value>> {
        Ok(self.files.entries()?.remove(&self.key))
    }

    fn registration_is_current(&self) -> io::Result<bool> {
        self.registration.as_ref().map_or(Ok(true), |registration| {
            Ok(registration.current(&self.files.name)?.as_ref() == Some(&registration.expected))
        })
    }
}

fn registered_key(identity: &[Value], marker: &str) -> String {
    format!("registered:{}", json!([identity, marker]))
}

fn scope_key(identity: &str) -> String {
    format!("scope:{identity}")
}

fn belongs_to_registration(key: &str, identity: &[Value]) -> bool {
    if let Some(key) = key.strip_prefix("registered:") {
        serde_json::from_str::<(Vec<Value>, String)>(key).is_ok_and(|(owner, _)| owner == identity)
    } else {
        let token = key.strip_prefix("scope:").unwrap_or(key);
        serde_json::from_str::<Vec<Value>>(token)
            .is_ok_and(|fields| matches!(fields.len(), 8 | 9) && fields.starts_with(identity))
    }
}

impl Store {
    async fn forget_client(&self, key: &str) -> io::Result<()> {
        if !self.entries()?.contains_key(key) {
            return Ok(());
        }
        let _lock = self.lock().await?;
        let mut entries = self.entries()?;
        if let Some(registration) = entries.remove(key) {
            if let Some(token_key) = registration["bound_to"].as_str() {
                entries.remove(token_key);
                entries.remove(&scope_key(token_key));
            }
            self.replace(entries)?;
        }
        Ok(())
    }

    fn for_definition(
        profile: Option<&Path>,
        name: &str,
        definition: &Definition,
    ) -> Option<(Self, Vec<Value>)> {
        Some((
            Self::named(name)?,
            Self::declaration_identity(profile, definition)?,
        ))
    }

    fn named(name: &str) -> Option<Self> {
        if !server_name(name) {
            return None;
        }
        Some(Self {
            root: crate::managed_sessions::state_directory()
                .ok()?
                .join("mcp-oauth-v1"),
            name: name.to_owned(),
        })
    }

    fn declaration_identity(profile: Option<&Path>, definition: &Definition) -> Option<Vec<Value>> {
        let declaration = match (definition.source, &definition.declaration) {
            ("user", _) => Value::Null,
            ("local" | "project", Declaration::Directory(path)) => json!(path.to_str()?),
            ("plugin", _) => {
                let plugin = definition.plugin.as_ref()?;
                json!([
                    plugin.label,
                    plugin.root.to_str()?,
                    plugin.project.to_str()?
                ])
            }
            _ => return None,
        };
        let profile = std::path::absolute(profile?).ok()?;
        let profile = profile
            .ancestors()
            .find_map(|ancestor| {
                let mut resolved = ancestor.canonicalize().ok()?;
                let suffix = profile.strip_prefix(ancestor).ok()?;
                resolved.extend(suffix.components());
                Some(resolved)
            })
            .unwrap_or(profile);
        Some(vec![
            json!(profile.to_str()?),
            json!(definition.source),
            declaration,
        ])
    }

    fn path(&self) -> PathBuf {
        self.root.join(format!("{}.json", self.name))
    }

    fn lock_path(&self) -> PathBuf {
        self.root.join(format!("{}.lock", self.name))
    }

    fn replace(&self, entries: Map<String, Value>) -> io::Result<()> {
        if entries.is_empty() {
            fs::remove_file(self.path())?;
            File::open(&self.root)?.sync_all()
        } else {
            self.write(entries)
        }
    }

    fn entries(&self) -> io::Result<Map<String, Value>> {
        let path = self.path();
        match path.symlink_metadata() {
            Ok(metadata) => validate_private(&metadata, false)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(error) => return Err(error),
        }
        validate_private(&self.root.symlink_metadata()?, true)?;
        let file = open_canonical_regular_file(&path)?;
        validate_private(&file.metadata()?, false)?;
        let mut bytes = Vec::new();
        file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > MAX_FILE {
            return Err(io::Error::other("MCP OAuth storage entry is too large"));
        }
        serde_json::from_slice(&bytes).map_err(|_| io::Error::other("Invalid MCP OAuth storage"))
    }

    async fn lock(&self) -> io::Result<FileLock> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)?;
        validate_private(&self.root.symlink_metadata()?, true)?;
        if self.root.canonicalize()? != self.root {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let path = self.lock_path();
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                open_canonical_regular_file(&path)?
            }
            Err(error) => return Err(error),
        };
        validate_private(&file.metadata()?, false)?;
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                file = match FileLock::try_exclusive(file) {
                    Ok(lock) => return Ok(lock),
                    Err(LockError::Held(file)) => file,
                    Err(LockError::Failed(error)) => return Err(error),
                };
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await?
    }

    fn write(&self, entries: Map<String, Value>) -> io::Result<()> {
        let serialized = Value::Object(entries).to_string();
        if serialized.len() > MAX_FILE {
            return Err(io::Error::other("MCP OAuth storage entry is too large"));
        }
        let staging = self.root.join(format!(
            ".{}.tmp",
            crate::managed_sessions::random_session_id()?
        ));
        let result = crate::sessions::write_private(&staging, &serialized)
            .and_then(|()| fs::rename(&staging, self.path()));
        if let Err(error) = result {
            let _ = fs::remove_file(staging);
            return Err(error);
        }
        File::open(&self.root)?.sync_all()
    }
}

fn expired(value: &Value) -> bool {
    value["expires_at"]
        .as_u64()
        .is_some_and(|expiration| expiration <= super::now())
}

fn validate_private(metadata: &fs::Metadata, directory: bool) -> io::Result<()> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    let matches = if directory {
        metadata.is_dir()
    } else {
        metadata.is_file()
    };
    if !matches
        || metadata.uid() != unsafe { geteuid() }
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn store_error(error: io::Error) -> String {
    format!("Cannot update private MCP OAuth storage: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_oauth_plugin_identity_is_scoped_to_installation_and_project() {
        let profile = Path::new("/fixture/profile");
        let identity = |source, root, project| {
            let mut definition = Definition::new(json!({}), source, false).unwrap();
            definition.plugin = Some(crate::mcp::PluginServer {
                id: None,
                official_channel_source: false,
                label: "plugin:demo:tools".into(),
                root: PathBuf::from(root),
                project: PathBuf::from(project),
                project_adopted: false,
                isolate_provider_environment: false,
                user_config: Default::default(),
            });
            Store::for_definition(Some(profile), "plugin_demo_tools", &definition)
                .unwrap()
                .1
        };
        let first = identity("plugin", "/fixture/plugin", "/fixture/project");
        assert_ne!(
            first,
            identity("plugin", "/fixture/plugin", "/fixture/other")
        );
        assert_ne!(
            first,
            identity("plugin", "/fixture/other", "/fixture/project")
        );
        assert_ne!(
            first,
            identity("user", "/fixture/plugin", "/fixture/project")
        );
    }

    #[test]
    fn mcp_oauth_private_registration_keeps_its_profile_identity_on_first_use() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let actual = workspace.path().join("actual");
        let alias = workspace.path().join("alias");
        fs::create_dir(&actual).unwrap();
        std::os::unix::fs::symlink(&actual, &alias).unwrap();
        let profile = alias.join("new-profile");
        let definition = Definition::new(json!({}), "user", false).unwrap();
        let (_, before) = Store::for_definition(Some(&profile), "fixture", &definition).unwrap();
        fs::create_dir(&profile).unwrap();
        let (_, after) = Store::for_definition(Some(&profile), "fixture", &definition).unwrap();
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn mcp_oauth_scope_upgrade_survives_reconnect_and_clears_on_new_sign_in() {
        let temporary = noa_code_tools::tempdir().unwrap();
        let entry = Entry {
            files: Store {
                root: temporary.path().canonicalize().unwrap().join("private"),
                name: "fixture".into(),
            },
            key: "fixture token identity".into(),
            client_key: None,
            resource: Url::parse("https://mcp.example/mcp").unwrap(),
            registration: None,
            rejected: Arc::default(),
        };
        let challenge = super::super::Challenge {
            scope: Some("files:write".into()),
            metadata: Some("https://mcp.example/metadata".into()),
            insufficient_scope: true,
        };
        entry.remember_scope(None, &challenge).await.unwrap();
        assert!(entry.pending_scope().unwrap().unwrap().token.is_none());
        let save = |token: &str| {
            json!({"access_token":token,"refresh_token":"fixture-refresh",
            "token_endpoint":"https://mcp.example/token","issuer":"https://mcp.example/",
            "login_id":"fixture-login"})
        };
        entry.save(save("first-fixture")).await.unwrap();
        assert!(entry.pending_scope().unwrap().is_none());
        let stale = super::super::bearer("stale-fixture").unwrap();
        entry
            .remember_scope(Some(&stale), &challenge)
            .await
            .unwrap();
        assert!(entry.pending_scope().unwrap().is_none());
        let current = entry
            .authorization(&HeaderMap::new())
            .await
            .unwrap()
            .unwrap();
        entry
            .remember_scope(Some(&current), &challenge)
            .await
            .unwrap();
        let another = Entry {
            key: "another resource".into(),
            ..entry.clone()
        };
        assert!(another.pending_scope().unwrap().is_none());
        let pending = entry.pending_scope().unwrap().unwrap();
        assert_eq!(pending.challenge.scope.as_deref(), Some("files:write"));
        assert_eq!(pending.token.unwrap().as_str(), "https://mcp.example/token");
        let error = entry.authorization(&HeaderMap::new()).await.unwrap_err();
        assert!(error.to_string().contains("needs additional permissions"));
        assert_eq!(
            entry.load().unwrap().unwrap()["refresh_token"],
            "fixture-refresh"
        );
        entry.save(save("second-fixture")).await.unwrap();
        assert!(entry.pending_scope().unwrap().is_none());
        assert_eq!(
            entry
                .authorization(&HeaderMap::new())
                .await
                .unwrap()
                .unwrap(),
            "Bearer second-fixture"
        );
    }

    #[tokio::test]
    async fn mcp_oauth_changes_do_not_recreate_state_after_registration_is_removed() {
        let temporary = noa_code_tools::tempdir().unwrap();
        let path = temporary.path().join(".mcp.json");
        let definition = json!({"type":"http","url":"https://mcp.example/mcp"});
        fs::write(
            &path,
            json!({"mcpServers":{"fixture":definition}}).to_string(),
        )
        .unwrap();
        let entry = Entry {
            files: Store {
                root: temporary.path().canonicalize().unwrap().join("private"),
                name: "fixture".into(),
            },
            key: "fixture token identity".into(),
            client_key: None,
            resource: Url::parse("https://mcp.example/mcp").unwrap(),
            registration: Some(Arc::new(SavedRegistration {
                path: path.clone(),
                project: None,
                expected: definition,
                project_file: true,
            })),
            rejected: Arc::default(),
        };
        let token = json!({"access_token":"synthetic-fixture"});
        entry.save(token.clone()).await.unwrap();
        entry
            .clear(None, async { Ok(HeaderMap::new()) })
            .await
            .unwrap();
        fs::write(path, r#"{"mcpServers":{}}"#).unwrap();
        let result = entry.save(token).await;
        assert_eq!(
            result.unwrap_err(),
            "MCP server registration changed during sign-in"
        );
        entry
            .remember_scope(
                None,
                &super::super::Challenge {
                    metadata: None,
                    scope: Some("files:write".into()),
                    insufficient_scope: true,
                },
            )
            .await
            .unwrap();
        assert!(!entry.files.path().exists());
    }

    #[tokio::test]
    async fn mcp_oauth_private_registration_stays_bound_across_logout() {
        let temporary = noa_code_tools::tempdir().unwrap();
        let entry = Entry {
            files: Store {
                root: temporary.path().canonicalize().unwrap().join("private"),
                name: "fixture".into(),
            },
            key: "fixture token identity".into(),
            client_key: Some("fixture registration".into()),
            resource: Url::parse("https://mcp.example/mcp").unwrap(),
            registration: None,
            rejected: Arc::default(),
        };
        entry.register_client("synthetic-value").await.unwrap();
        let issuer = Url::parse("https://issuer.example/tenant").unwrap();
        let endpoint = Url::parse("https://issuer.example/token").unwrap();
        assert!(entry.bind_client(&issuer, &endpoint).await.is_ok());
        entry
            .save(json!({"access_token":"fixture-token","login_id":"fixture-login"}))
            .await
            .unwrap();
        assert!(
            entry
                .clear(None, async { Ok(HeaderMap::new()) })
                .await
                .unwrap()
        );
        assert!(entry.client_is_registered());
        assert!(entry.load().unwrap().is_none());
        let changed = Url::parse("https://another.example/token").unwrap();
        assert!(entry.bind_client(&issuer, &changed).await.is_err());
        let changed_identity = Entry {
            key: "another resource token".into(),
            ..entry.clone()
        };
        assert!(changed_identity.registered_client().is_err());
        entry
            .files
            .forget_client(entry.client_key.as_deref().unwrap())
            .await
            .unwrap();
        assert!(!entry.files.path().exists());
        assert!(
            entry
                .save(json!({"access_token":"fixture-token"}))
                .await
                .is_err()
        );
    }
}
