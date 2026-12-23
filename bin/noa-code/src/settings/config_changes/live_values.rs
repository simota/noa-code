use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::peer_messaging::Inbound;
use crate::settings::{CROSS_SESSION_INBOUND, DIALOG_EXPIRY, TimeoutPreset};

use super::{DIALOG_TIMEOUT_ENV, State};

#[derive(Default)]
pub(super) struct InboundLayers {
    pub(super) user: Option<PathBuf>,
    pub(super) workspace: Vec<PathBuf>,
    pub(super) flag: Option<Inbound>,
    pub(super) managed: Option<Inbound>,
}

pub(super) fn inbound_value(layer: &Map<String, Value>) -> Option<Inbound> {
    layer.get(CROSS_SESSION_INBOUND).and_then(Inbound::parse)
}

#[derive(Default)]
pub(super) struct DialogLayers {
    pub(super) user: Option<PathBuf>,
    pub(super) flag: DialogLayer,
    pub(super) managed: DialogLayer,
}

#[derive(Default)]
pub(super) struct DialogLayer {
    preset: Option<TimeoutPreset>,
    millis: Option<i64>,
}

impl DialogLayer {
    pub(super) fn from_layers<'a>(
        layers: impl DoubleEndedIterator<Item = &'a Map<String, Value>>,
    ) -> Self {
        let mut values = Self::default();
        for layer in layers.rev() {
            values.preset = values
                .preset
                .or_else(|| TimeoutPreset::parse(layer.get(DIALOG_EXPIRY)?.as_str()?));
            values.millis = values.millis.or_else(|| {
                layer
                    .get("env")?
                    .get(DIALOG_TIMEOUT_ENV)?
                    .as_str()?
                    .parse()
                    .ok()
            });
        }
        values
    }
}

impl State {
    pub(super) fn dialog_values(&self) -> (TimeoutPreset, bool, Option<i64>) {
        let user = DialogLayer::from_layers(
            self.dialog
                .user
                .as_ref()
                .and_then(|path| self.entries.get(path))
                .and_then(|entry| entry.layer.as_deref())
                .into_iter(),
        );
        let fixed = self.dialog.managed.preset.or(self.dialog.flag.preset);
        let preset = fixed.or(user.preset).unwrap_or(TimeoutPreset::FiveMinutes);
        let millis = self
            .dialog
            .managed
            .millis
            .or(self.dialog.flag.millis)
            .or(user.millis);
        (preset, fixed.is_some(), millis)
    }
}

pub(super) struct StyleLayers {
    pub(super) files: Vec<PathBuf>,
    pub(super) flag: Option<String>,
    pub(super) managed: Option<String>,
}

pub(super) fn output_style(layer: &Map<String, Value>) -> Option<String> {
    layer
        .get("outputStyle")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

pub(super) fn managed_style(layers: &[Map<String, Value>]) -> Option<String> {
    layers.iter().rev().find_map(output_style)
}
