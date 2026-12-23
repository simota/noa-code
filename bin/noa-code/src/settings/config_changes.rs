use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::task::JoinHandle;

use crate::mcp::sdk::Host;
use crate::peer_messaging::Inbound;
use crate::sdk_hooks::Hooks;

use super::directory::watch::Stamp;
use super::{
    CROSS_SESSION_INBOUND, DIALOG_EXPIRY, SettingsLayer, TimeoutPreset, object, read_file,
};

mod live_values;
mod source;
mod watcher;

use live_values::{
    DialogLayer, DialogLayers, InboundLayers, StyleLayers, inbound_value, output_style,
};

const POLICY: &str = "policy_settings";
const DIALOG_TIMEOUT_ENV: &str = "CLAUDE_CODE_USER_DIALOG_TIMEOUT_MS";

type Layer = Arc<Map<String, Value>>;

#[derive(Clone)]
pub(super) struct FlagLayer {
    pub(super) directory: PathBuf,
    pub(super) values: Layer,
    pub(super) path: Option<PathBuf>,
}

#[derive(Clone, Default)]
pub(crate) struct Files(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    commands: bool,
    sdk: Option<(Hooks, Host)>,
    entries: BTreeMap<PathBuf, Entry>,
    styles: Option<StyleLayers>,
    dialog: DialogLayers,
    inbound: InboundLayers,
}

struct Entry {
    seen: Option<Stamp>,
    layer: Option<Layer>,
    blocked: bool,
}

pub(crate) struct Watch(JoinHandle<()>);

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Files {
    pub(super) fn configure_inbound<'a>(
        &self,
        files: impl Iterator<Item = SettingsLayer<'a>>,
        flag: Option<&FlagLayer>,
        managed: &[Map<String, Value>],
    ) {
        let mut inbound = InboundLayers {
            flag: flag.and_then(|flag| inbound_value(&flag.values)),
            managed: managed.iter().rev().find_map(inbound_value),
            ..InboundLayers::default()
        };
        for file in files {
            if file.root.is_none() {
                inbound.user = Some(file.path);
            } else {
                inbound.workspace.push(file.path);
            }
        }
        self.0.lock().expect("configuration watcher").inbound = inbound;
    }

    pub(crate) fn cross_session_inbound(&self) -> (Option<Inbound>, bool) {
        let state = self.0.lock().expect("configuration watcher");
        let sources = &state.inbound;
        let value_at = |path: &PathBuf| {
            let layer = state.entries.get(path)?.layer.as_deref()?;
            inbound_value(layer)
        };
        let fixed = sources.managed.or(sources.flag);
        let ordinary = fixed.or_else(|| sources.user.as_ref().and_then(value_at));
        let workspace = sources.workspace.iter().filter_map(value_at).max();
        let stricter = workspace.filter(|mode| *mode > ordinary.unwrap_or(Inbound::Accept));
        (stricter.or(ordinary), fixed.is_some())
    }

    pub(super) fn configure_dialog_expiry(
        &self,
        user: Option<PathBuf>,
        flag: Option<&FlagLayer>,
        managed: &[Map<String, Value>],
    ) {
        self.0.lock().expect("configuration watcher").dialog = DialogLayers {
            user,
            flag: DialogLayer::from_layers(flag.into_iter().map(|flag| flag.values.as_ref())),
            managed: DialogLayer::from_layers(managed.iter()),
        };
    }

    pub(super) fn dialog_expiry(&self) -> (TimeoutPreset, bool) {
        let (preset, fixed, _) = self
            .0
            .lock()
            .expect("configuration watcher")
            .dialog_values();
        (preset, fixed)
    }

    pub(crate) fn dialog_deadline(&self) -> Option<Duration> {
        let (preset, _, millis) = self
            .0
            .lock()
            .expect("configuration watcher")
            .dialog_values();
        match millis.or_else(|| std::env::var(DIALOG_TIMEOUT_ENV).ok()?.parse().ok()) {
            Some(millis) if millis > 0 => Some(Duration::from_millis(millis as u64)),
            Some(_) => None,
            None => preset.duration(),
        }
    }

    pub(super) fn loaded_paths(&self) -> impl Iterator<Item = PathBuf> + use<> {
        self.0
            .lock()
            .expect("configuration watcher")
            .entries
            .iter()
            .filter(|(_, entry)| !entry.blocked && entry.layer.is_some())
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>()
            .into_iter()
    }

    pub(super) fn load(
        &self,
        path: &Path,
        root: Option<&Path>,
    ) -> io::Result<Option<Map<String, Value>>> {
        let seen = Stamp::at(path).ok().flatten();
        let result = read_file(path, root).map(|bytes| object(&bytes));
        let layer = result
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .cloned()
            .map(Arc::new);
        self.0
            .lock()
            .expect("configuration watcher")
            .entries
            .insert(
                path.to_owned(),
                Entry {
                    seen,
                    layer,
                    blocked: false,
                },
            );
        result
    }

    pub(crate) fn output_style(&self) -> Option<Option<String>> {
        let state = self.0.lock().expect("configuration watcher");
        let styles = state.styles.as_ref()?;
        Some(
            styles
                .managed
                .as_ref()
                .or(styles.flag.as_ref())
                .cloned()
                .or_else(|| {
                    styles.files.iter().rev().find_map(|path| {
                        state
                            .entries
                            .get(path)?
                            .layer
                            .as_deref()
                            .and_then(output_style)
                    })
                }),
        )
    }

    pub(super) fn set_sdk(&self, sdk: Option<(Hooks, Host)>) {
        self.0.lock().expect("configuration watcher").sdk = sdk;
    }

    pub(super) fn applied(&self, path: &Path) -> Option<Option<Layer>> {
        let state = self.0.lock().expect("configuration watcher");
        let entry = state.entries.get(path)?;
        (entry.blocked || state.commands || state.sdk.is_some()).then(|| entry.layer.clone())
    }

    pub(super) fn accepted(&self, path: &Path) -> Option<Option<Layer>> {
        let state = self.0.lock().expect("configuration watcher");
        state.styles.as_ref()?;
        state.entries.get(path).map(|entry| entry.layer.clone())
    }

    pub(crate) fn saved(&self, path: &Path, layer: &Map<String, Value>, fields: &[&str]) {
        self.saved_fields(path, layer, layer, fields);
    }

    pub(super) fn saved_fields(
        &self,
        path: &Path,
        layer: &Map<String, Value>,
        accepted: &Map<String, Value>,
        fields: &[&str],
    ) {
        let mut state = self.0.lock().expect("configuration watcher");
        let dialog_saved =
            state.dialog.user.as_deref() == Some(path) && fields.contains(&DIALOG_EXPIRY);
        let inbound_saved =
            state.inbound.user.as_deref() == Some(path) && fields.contains(&CROSS_SESSION_INBOUND);
        if state.styles.is_none() && !dialog_saved && !inbound_saved {
            return;
        }
        let Some(entry) = state.entries.get_mut(path) else {
            return;
        };
        if let Ok(stamp) = Stamp::at(path)
            && read_file(path, None)
                .ok()
                .and_then(|bytes| object(&bytes))
                .as_ref()
                == Some(layer)
            && Stamp::at(path).is_ok_and(|current| current == stamp)
        {
            entry.seen = stamp;
            let mut applied = entry.layer.as_deref().cloned().unwrap_or_default();
            for &field in fields {
                if let Some(value) = accepted.get(field) {
                    applied.insert(field.into(), value.clone());
                } else {
                    applied.remove(field);
                }
            }
            entry.blocked = &applied != layer;
            entry.layer = Some(Arc::new(applied));
        }
    }
}

#[cfg(test)]
mod tests;
